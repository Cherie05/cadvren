//! Synchronous frame jobs on persistent, bounded tile workers.
use crate::{Control, Result};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc, Condvar, Mutex,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Kernel = unsafe fn(usize, usize) -> u64;
#[derive(Clone, Copy)]
struct Job {
    context: usize,
    kernel: Kernel,
    count: usize,
}
struct State {
    generation: u64,
    finished: usize,
    job: Option<Job>,
    stop: bool,
    failed: bool,
}
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
    next: AtomicUsize,
    reused: AtomicU64,
    control: Arc<Control>,
}
pub struct TilePool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}
impl TilePool {
    pub fn new(count: usize, control: Arc<Control>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                generation: 0,
                finished: 0,
                job: None,
                stop: false,
                failed: false,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
            next: AtomicUsize::new(0),
            reused: AtomicU64::new(0),
            control,
        });
        let workers = (0..count.max(1))
            .map(|_| {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    crate::system::background_worker();
                    let mut generation = 0;
                    let mut governor = Governor::new();
                    loop {
                        let mut state = shared.state.lock().unwrap();
                        while !state.stop && state.generation == generation {
                            state = shared.wake.wait(state).unwrap();
                        }
                        if state.stop {
                            break;
                        }
                        generation = state.generation;
                        let job = state.job.unwrap();
                        drop(state);
                        governor.begin();
                        #[cfg(test)]
                        crate::allocation::enable(
                            crate::allocation::TRACK_WORKERS.load(Ordering::SeqCst),
                        );
                        let mut local_reused = 0;
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            while !shared.control.is_cancelled() {
                                let index = shared.next.fetch_add(1, Ordering::Relaxed);
                                if index >= job.count {
                                    break;
                                }
                                // SAFETY: run() retains the context until every worker finishes.
                                // Kernels partition all output writes by disjoint tile index.
                                let reused = unsafe { (job.kernel)(job.context, index) };
                                local_reused += reused;
                                governor.checkpoint(&shared.control);
                            }
                        }));
                        shared.reused.fetch_add(local_reused, Ordering::Relaxed);
                        #[cfg(test)]
                        crate::allocation::enable(false);
                        let mut state = shared.state.lock().unwrap();
                        if result.is_err() {
                            state.failed = true;
                            shared.next.store(job.count, Ordering::Relaxed);
                        }
                        state.finished += 1;
                        shared.done.notify_one();
                    }
                })
            })
            .collect();
        Self { shared, workers }
    }
    pub fn run<T: Sync>(
        &mut self,
        context: &T,
        count: usize,
        kernel: fn(&T, usize) -> u64,
    ) -> Result<u64> {
        struct Call<'a, T> {
            context: &'a T,
            kernel: fn(&T, usize) -> u64,
        }
        unsafe fn invoke<T>(pointer: usize, index: usize) -> u64 {
            // SAFETY: this pointer references Call<T> kept on run's stack until completion.
            let call = unsafe { &*(pointer as *const Call<'_, T>) };
            (call.kernel)(call.context, index)
        }
        let call = Call { context, kernel };
        let mut state = self.shared.state.lock().unwrap();
        self.shared.next.store(0, Ordering::Relaxed);
        self.shared.reused.store(0, Ordering::Relaxed);
        state.finished = 0;
        state.failed = false;
        state.generation = state.generation.wrapping_add(1);
        state.job = Some(Job {
            context: &call as *const _ as usize,
            kernel: invoke::<T>,
            count,
        });
        self.shared.wake.notify_all();
        while state.finished < self.workers.len() {
            state = self.shared.done.wait(state).unwrap();
        }
        state.job = None;
        if state.failed {
            return Err("tile worker panicked".into());
        }
        if self.shared.control.is_cancelled() {
            return Err("job cancelled".into());
        }
        Ok(self.shared.reused.load(Ordering::Relaxed))
    }
}
impl Drop for TilePool {
    fn drop(&mut self) {
        {
            let mut s = self.shared.state.lock().unwrap();
            s.stop = true;
            self.shared.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Per-worker duty pacing at ~2ms tile batches; integrates oversleep error.
/// Jitter >50ms lowers that worker's next batch budget rather than spawning more work.
struct Governor {
    batch: Instant,
    integral: f64,
    correction: f64,
    jitter: bool,
}
impl Governor {
    fn new() -> Self {
        Self {
            batch: Instant::now(),
            integral: 0.0,
            correction: 0.0,
            jitter: false,
        }
    }
    fn begin(&mut self) {
        self.batch = Instant::now();
    }
    fn plan(&self, active: f64, duty: f64) -> (f64, f64) {
        let effective = if self.jitter { duty.min(0.25) } else { duty };
        let desired = active * (1.0 / effective - 1.0);
        let request = (desired + self.correction).clamp(0.0, 0.25);
        (desired, request)
    }
    fn record(&mut self, desired: f64, actual: f64, request: f64) {
        let error = desired - actual;
        self.integral = (self.integral + error).clamp(-0.01, 0.01);
        self.correction = 0.3 * error + 0.1 * self.integral;
        self.jitter = actual - request > 0.05;
        self.batch = Instant::now();
    }
    fn checkpoint(&mut self, control: &Control) {
        let active = self.batch.elapsed().as_secs_f64();
        if active < 0.002 {
            return;
        }
        let duty = f64::from_bits(control.cpu.load(Ordering::Relaxed)) / 100.0;
        let effective = if self.jitter { duty.min(0.25) } else { duty };
        let (desired, request) = self.plan(active, duty);
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < request && !control.is_cancelled() {
            std::thread::sleep(Duration::from_secs_f64(
                (request - start.elapsed().as_secs_f64()).clamp(0.0, 0.002),
            ));
            if f64::from_bits(control.cpu.load(Ordering::Relaxed)) / 100.0 > effective {
                break;
            }
        }
        let actual = start.elapsed().as_secs_f64();
        self.record(desired, actual, request);
    }
}

/// A borrowed output, writable only through disjoint tile jobs.
pub struct Output<'a> {
    pointer: *mut u8,
    len: usize,
    _borrow: std::marker::PhantomData<&'a mut [u8]>,
}
// SAFETY: each kernel owns a nonoverlapping rectangle; run() provides a completion barrier.
unsafe impl Sync for Output<'_> {}
impl<'a> Output<'a> {
    pub fn new(slice: &'a mut [u8]) -> Self {
        Self {
            pointer: slice.as_mut_ptr(),
            len: slice.len(),
            _borrow: std::marker::PhantomData,
        }
    }
    /// # Safety
    /// Caller must own the disjoint destination range `[index..index + source.len()]`.
    pub unsafe fn row(&self, index: usize, source: &[u8]) -> bool {
        assert!(index
            .checked_add(source.len())
            .is_some_and(|end| end <= self.len));
        // SAFETY: caller owns a disjoint destination row within the output slice.
        unsafe { crate::simd::store_row(self.pointer.add(index), source) }
    }
    /// # Safety
    /// Caller must own the disjoint destination range `[index..index + source.len()]`.
    pub unsafe fn copy(&self, index: usize, source: &[u8]) {
        assert!(index
            .checked_add(source.len())
            .is_some_and(|end| end <= self.len));
        // SAFETY: bounds checked above and caller guarantees nonoverlapping ownership.
        unsafe {
            std::ptr::copy_nonoverlapping(source.as_ptr(), self.pointer.add(index), source.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_reductions_are_reported_after_the_completion_barrier() {
        for workers in [1, 4] {
            let mut pool = TilePool::new(workers, Arc::new(Control::new(100.0)));
            assert_eq!(
                pool.run(&(), 257, |_, i| u64::from(i.is_multiple_of(2)))
                    .unwrap(),
                129
            );
            assert_eq!(pool.run(&(), 17, |_, _| 1).unwrap(), 17);
        }
    }
    #[test]
    fn governor_duty_plan_and_jitter_backoff_stay_bounded() {
        let mut g = Governor::new();
        let (desired, request) = g.plan(0.002, 1.0);
        assert_eq!(desired, 0.0);
        assert_eq!(request, 0.0);

        let (desired, request) = g.plan(0.002, 0.5);
        assert!((desired - 0.002).abs() < 1e-12);
        assert!((request - 0.002).abs() < 1e-12);

        // Extreme low duty is clamped to the 250 ms sleep cap.
        let (_, request) = g.plan(0.010, 0.01);
        assert_eq!(request, 0.25);

        // Scheduling jitter > 50 ms activates backoff capping duty at 25% and clamps integral.
        g.record(0.002, 0.062, 0.002);
        assert!(g.jitter);
        assert_eq!(g.integral, -0.01);
        let (backed_off, _) = g.plan(0.002, 1.0);
        assert!((backed_off - 0.006).abs() < 1e-12);

        // Recovering without jitter clears backoff and clamps positive integral.
        g.record(0.2, 0.0, 0.2);
        assert!(!g.jitter);
        assert_eq!(g.integral, 0.01);
    }
}
