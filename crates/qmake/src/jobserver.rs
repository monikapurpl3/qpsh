//! GNU make jobserver on Windows: a named semaphore whose name travels in
//! MAKEFLAGS as `--jobserver-auth=NAME`. Interoperates with GNU make for
//! Windows (mingw32-make) and other tools that speak the protocol.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

type HANDLE = *mut c_void;

unsafe extern "system" {
    fn CreateSemaphoreW(attrs: *mut c_void, initial: i32, max: i32, name: *const u16) -> HANDLE;
    fn OpenSemaphoreW(access: u32, inherit: i32, name: *const u16) -> HANDLE;
    fn ReleaseSemaphore(h: HANDLE, count: i32, prev: *mut i32) -> i32;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn CloseHandle(h: HANDLE) -> i32;
    fn GetCurrentProcessId() -> u32;
}

const SEMAPHORE_ALL_ACCESS: u32 = 0x1F0003;
const WAIT_OBJECT_0: u32 = 0;

pub struct JobServer {
    h: HANDLE,
    pub name: String,
}

unsafe impl Send for JobServer {}
unsafe impl Sync for JobServer {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl JobServer {
    /// New jobserver holding `tokens` tokens (jobs - 1).
    pub fn create(tokens: usize) -> Option<JobServer> {
        let pid = unsafe { GetCurrentProcessId() };
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("gmake_semaphore_{pid}_{n}");
        let t = tokens.min(4096) as i32;
        let h = unsafe { CreateSemaphoreW(std::ptr::null_mut(), t, t.max(1), wide(&name).as_ptr()) };
        if h.is_null() {
            return None;
        }
        Some(JobServer { h, name })
    }

    pub fn open(name: &str) -> Option<JobServer> {
        let h = unsafe { OpenSemaphoreW(SEMAPHORE_ALL_ACCESS, 0, wide(name).as_ptr()) };
        if h.is_null() {
            return None;
        }
        Some(JobServer { h, name: name.to_string() })
    }

    pub fn try_acquire(&self) -> bool {
        unsafe { WaitForSingleObject(self.h, 0) == WAIT_OBJECT_0 }
    }

    /// Wait up to `ms` for a token.
    pub fn acquire_timeout(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.h, ms) == WAIT_OBJECT_0 }
    }

    pub fn release(&self) {
        unsafe {
            ReleaseSemaphore(self.h, 1, std::ptr::null_mut());
        }
    }
}

impl Drop for JobServer {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.h);
        }
    }
}

/// Acquire a token in the background; `cancel` aborts (releasing a token
/// that arrives after cancellation).
pub fn acquire_async(js: Arc<JobServer>, cancel: Arc<AtomicBool>, done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        loop {
            if cancel.load(Ordering::SeqCst) || qcore::interrupted() {
                return;
            }
            if js.acquire_timeout(100) {
                if cancel.load(Ordering::SeqCst) {
                    js.release();
                    return;
                }
                done();
                return;
            }
        }
    });
}
