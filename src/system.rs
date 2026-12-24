//! Background child scheduling and sampled process-tree resources.
use std::process::Command;
use std::time::Instant;

/// Lower only a child or worker, never the foreground Studio thread.
pub fn background_command(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec calls only async-signal-safe OS functions, allocates nothing,
        // and changes the child process after fork. Priority changes are best effort.
        unsafe {
            command.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                #[cfg(target_os = "linux")]
                libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00004000); // BELOW_NORMAL_PRIORITY_CLASS
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Resources {
    pub engine_cpu: f64,
    pub combined_cpu: f64,
    pub engine_rss_kib: u64,
    pub combined_rss_kib: u64,
    pub child_processes: usize,
}
pub struct ResourceMonitor {
    last: Instant,
    #[cfg(target_os = "linux")]
    ticks: std::collections::HashMap<(u32, u64), u64>,
    #[cfg(target_os = "linux")]
    hz: f64,
}
impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new()
    }
}
impl ResourceMonitor {
    pub fn new() -> Self {
        Self {
            last: Instant::now(),
            #[cfg(target_os = "linux")]
            ticks: std::collections::HashMap::new(),
            #[cfg(target_os = "linux")]
            // SAFETY: sysconf has no pointer arguments or mutable process effects.
            hz: unsafe { libc::sysconf(libc::_SC_CLK_TCK).max(1) } as f64,
        }
    }
    /// Percentages are in units of one logical CPU (100% = one fully busy core).
    /// Linux sums resident sizes, including shared pages; short-lived children
    /// can exit between samples. This is sampled accounting, not a cgroup quota.
    pub fn sample(&mut self) -> Option<Resources> {
        #[cfg(target_os = "linux")]
        {
            let root = std::process::id();
            let elapsed = self.last.elapsed().as_secs_f64().max(0.001);
            let mut pending = vec![root];
            let mut seen = std::collections::HashSet::new();
            let mut current = std::collections::HashMap::new();
            let mut out = Resources::default();
            while let Some(pid) = pending.pop() {
                if !seen.insert(pid) {
                    continue;
                }
                // A process may fork from any thread, not only its main thread.
                if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
                    for task in tasks.flatten() {
                        if let Ok(children) = std::fs::read_to_string(task.path().join("children"))
                        {
                            pending.extend(
                                children
                                    .split_whitespace()
                                    .filter_map(|s| s.parse::<u32>().ok()),
                            );
                        }
                    }
                }
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                    continue;
                };
                let Some((_, tail)) = stat.rsplit_once(')') else {
                    continue;
                };
                let fields: Vec<_> = tail.split_whitespace().collect();
                let get = |i: usize| {
                    fields
                        .get(i)
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0)
                };
                let key = (pid, get(19));
                let ticks = get(11) + get(12);
                let old =
                    self.ticks
                        .get(&key)
                        .copied()
                        .unwrap_or(if pid == root { ticks } else { 0 });
                let cpu = ticks.saturating_sub(old) as f64 / self.hz / elapsed * 100.0;
                current.insert(key, ticks);
                let rss = std::fs::read_to_string(format!("/proc/{pid}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines().find_map(|l| {
                            l.strip_prefix("VmRSS:")
                                .and_then(|v| v.split_whitespace().next())
                                .and_then(|v| v.parse::<u64>().ok())
                        })
                    })
                    .unwrap_or(0);
                out.combined_cpu += cpu;
                out.combined_rss_kib += rss;
                if pid == root {
                    out.engine_cpu = cpu;
                    out.engine_rss_kib = rss;
                } else {
                    out.child_processes += 1;
                }
            }
            self.ticks = current;
            self.last = Instant::now();
            Some(out)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.last = Instant::now();
            None
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn background_child_is_counted_and_lower_priority() {
        let mut command = Command::new("sleep");
        command.arg("1");
        background_command(&mut command);
        let mut child = command.spawn().unwrap();
        let mut monitor = ResourceMonitor::new();
        let stats = monitor.sample().unwrap();
        assert!(stats.child_processes >= 1);
        assert!(stats.combined_rss_kib >= stats.engine_rss_kib);
        // SAFETY: querying priority of our own child.
        assert!(unsafe { libc::getpriority(libc::PRIO_PROCESS, child.id()) } >= 10);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

/// Called by persistent background workers, never the UI thread.
pub fn background_worker() {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    // SAFETY: requests a lower scheduling priority for the calling worker.
    unsafe {
        #[cfg(target_os = "linux")]
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        #[cfg(target_os = "linux")]
        {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = 0;
            libc::sched_setscheduler(0, libc::SCHED_BATCH, &param);
        }
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
            }
            pthread_set_qos_class_self_np(0x11, 0); // QOS_CLASS_UTILITY
        }
    }
    #[cfg(windows)]
    unsafe {
        #[repr(C)]
        struct ThreadPowerThrottlingState {
            version: u32,
            control_mask: u32,
            state_mask: u32,
        }
        const THREAD_POWER_THROTTLING: u32 = 3;
        const THREAD_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
        const THREAD_POWER_THROTTLING_EXECUTION_SPEED: u32 = 1;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut std::ffi::c_void;
            fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
            fn SetThreadInformation(
                thread: *mut std::ffi::c_void,
                class: u32,
                info: *const std::ffi::c_void,
                size: u32,
            ) -> i32;
        }
        let thread = GetCurrentThread();
        SetThreadPriority(thread, -1);
        let state = ThreadPowerThrottlingState {
            version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        };
        // Best-effort EcoQoS request; older Windows versions simply return 0.
        SetThreadInformation(
            thread,
            THREAD_POWER_THROTTLING,
            (&state as *const ThreadPowerThrottlingState).cast(),
            std::mem::size_of::<ThreadPowerThrottlingState>() as u32,
        );
    }
}
