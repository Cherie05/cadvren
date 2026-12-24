//! Test-only allocator instrumentation; no instrumentation in release products.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
thread_local! {static ENABLED:Cell<bool>=const {Cell::new(false)};}
static COUNT: AtomicUsize = AtomicUsize::new(0);
pub static TRACK_WORKERS: AtomicBool = AtomicBool::new(false);
pub fn enable(value: bool) {
    ENABLED.with(|flag| flag.set(value));
}
struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ENABLED.with(Cell::get) {
            COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if ENABLED.with(Cell::get) {
            COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(p, layout, size) }
    }
}
#[test]
fn processing_hot_loop_has_zero_allocations() {
    use crate::{flow::Flow, scale, tiles::TilePool, Control, Video};
    use std::sync::Arc;
    let v = Video {
        width: 1920,
        height: 1080,
        fps_num: 30,
        fps_den: 1,
        chroma: "420jpeg".into(),
    };
    let mut a = vec![128; v.size().unwrap()];
    let mut b = a.clone();
    for (i, p) in a.iter_mut().enumerate() {
        *p = (i * 17) as u8;
    }
    for (i, p) in b.iter_mut().enumerate() {
        *p = (i * 19) as u8;
    }
    let mut up_a = vec![0; v.doubled().unwrap().size().unwrap()];
    let mut up_b = up_a.clone();
    let mut middle = up_a.clone();
    let mut pool = TilePool::new(4, Arc::new(Control::new(100.0)));
    let mut flow = Flow::new(&v);
    scale::upscale_parallel(&a, &v, &mut up_a, None, &mut pool).unwrap();
    COUNT.store(0, Ordering::SeqCst);
    TRACK_WORKERS.store(true, Ordering::SeqCst);
    enable(true);
    for _ in 0..2 {
        scale::upscale_parallel(&b, &v, &mut up_b, Some((&a, &up_a)), &mut pool).unwrap();
        flow.estimate(&a, &b, 1.0, &mut pool).unwrap();
        flow.render(&up_a, &up_b, &mut middle, 2, &mut pool)
            .unwrap();
    }
    enable(false);
    TRACK_WORKERS.store(false, Ordering::SeqCst);
    assert_eq!(
        COUNT.load(Ordering::SeqCst),
        0,
        "frame-kernel allocation count"
    );
}
