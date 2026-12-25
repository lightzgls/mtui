//! How deep a script may nest.
//!
//! Reading, running and matching all call themselves, and a program that runs
//! out of stack is ended by the system. So each of them asks here first, and
//! the script fails instead of MTUI.

use std::cell::Cell;

/// YouTube's scripts use 50 KB. Debug builds need several times as much for the
/// same depth.
const ROOM: usize = if cfg!(debug_assertions) { 64 << 20 } else { 4 << 20 };
/// The rest is for what does not ask, such as freeing something nested.
const LIMIT: usize = ROOM / 4 * 3;

thread_local! {
    /// Where the stack of a thread made here starts.
    static START: Cell<usize> = const { Cell::new(0) };
}

/// Runs `work` on a thread of its own. `None` if it panicked.
pub fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> std::io::Result<Option<T>> {
    let work = move || {
        START.set(here());
        work()
    };
    Ok(std::thread::Builder::new().name("script".into()).stack_size(ROOM).spawn(work)?.join().ok())
}

pub fn is_full() -> bool {
    // Stacks grow towards lower addresses on every system MTUI runs on.
    let used = START.get().saturating_sub(here());
    #[cfg(test)]
    MOST.fetch_max(used, std::sync::atomic::Ordering::Relaxed);
    used > LIMIT
}

/// The most that was in use when anything asked.
#[cfg(test)]
pub static MOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline(never)]
fn here() -> usize {
    let place = 0_u8;
    std::ptr::from_ref(std::hint::black_box(&place)).addr()
}
