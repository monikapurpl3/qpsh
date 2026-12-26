//! Threads for the parts of pipelines and for make's recipes. Making one takes
//! Windows about 40 µs, more than most of them have to do, so they are kept for
//! the next one for a while.

use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

type Job = Box<dyn FnOnce(&Arc<Slot>) + Send>;

/// Where a waiting thread gets its next job.
#[derive(Default)]
struct Slot {
    job: Mutex<Option<Job>>,
    come: Condvar,
}

static IDLE: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());
const KEEP: usize = 64;
const WAIT: Duration = Duration::from_secs(10);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a job will return.
pub struct Handle<T>(Arc<(Mutex<Option<std::thread::Result<T>>>, Condvar)>);

impl<T> Handle<T> {
    /// Wait for the end; an error if the job panicked.
    pub fn join(self) -> std::thread::Result<T> {
        let mut r = lock(&self.0.0);
        loop {
            match r.take() {
                Some(r) => return r,
                None => r = self.0.1.wait(r).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }
}

/// Run `f` on a thread of its own, with a large stack.
pub fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<Handle<T>> {
    let done = Arc::new((Mutex::new(None), Condvar::new()));
    let told = done.clone();
    let mut job: Job = Box::new(move |slot| {
        let r = catch_unwind(AssertUnwindSafe(f));
        // Free before anyone knows: the next pipeline finds this thread.
        let mut idle = lock(&IDLE);
        if idle.len() < KEEP {
            idle.push(slot.clone());
        }
        drop(idle);
        *lock(&told.0) = Some(r);
        told.1.notify_one();
    });
    if let Some(s) = lock(&IDLE).pop() {
        *lock(&s.job) = Some(job);
        s.come.notify_one();
        return Ok(Handle(done));
    }
    std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
        let slot = Arc::new(Slot::default());
        let view = crate::signals::view();
        loop {
            job(&slot);
            // (What the job's signals were is nothing to the next one.)
            crate::signals::set_view(view.clone());
            let mut next = lock(&slot.job);
            loop {
                if let Some(j) = next.take() {
                    job = j;
                    break;
                }
                let (n, late) = slot.come.wait_timeout(next, WAIT).unwrap_or_else(|e| e.into_inner());
                next = n;
                if late.timed_out() && next.is_none() {
                    // (Nobody gives it a job once it is off the list; one who
                    // took it from there before is about to.)
                    drop(next);
                    let mut idle = lock(&IDLE);
                    let at = idle.iter().position(|s| Arc::ptr_eq(s, &slot));
                    match at {
                        Some(i) => {
                            idle.remove(i);
                            return;
                        }
                        None if Arc::strong_count(&slot) == 1 => return,
                        None => {}
                    }
                    drop(idle);
                    next = lock(&slot.job);
                }
            }
        }
    })?;
    Ok(Handle(done))
}

#[cfg(test)]
mod tests {
    #[test]
    fn jobs() {
        // One after the other, many at once, one inside another, a panic.
        for i in 0..200 {
            assert_eq!(super::spawn(move || i * 2).unwrap().join().unwrap(), i * 2);
        }
        let all: Vec<_> = (0..64).map(|i| super::spawn(move || (0..i).map(|k| super::spawn(move || k).unwrap().join().unwrap()).sum::<u64>()).unwrap()).collect();
        for (i, h) in all.into_iter().enumerate() {
            let i = i as u64;
            assert_eq!(h.join().unwrap(), i * i.saturating_sub(1) / 2);
        }
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        assert!(super::spawn(|| panic!("no")).unwrap().join().is_err());
        std::panic::set_hook(hook);
        assert_eq!(super::spawn(|| 1).unwrap().join().unwrap(), 1);
    }
}
