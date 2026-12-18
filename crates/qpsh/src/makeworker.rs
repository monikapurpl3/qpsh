//! `QMAKE_ISOLATE=1`: make recipes run in qpsh worker processes, so a crash
//! (which can't be contained inside a process) ends one recipe instead of
//! make and every parallel job.
//!
//! Starting a process per recipe line costs about 13 ms, which made isolated
//! builds up to 40% slower. Workers are started once per job slot instead,
//! and each takes one recipe at a time over a pipe: the script, directory,
//! exported variables and its fds 0-2 (handles duplicated into the worker).
//! Every recipe still gets a fresh shell, built exactly as an in-process
//! recipe's is ([`crate::shell::exec::Shell::from_env`]). A worker that
//! crashes is replaced.
//!
//! The pool belongs to the process, not to one make: recursive makes (CMake
//! runs `make depend` then `make build` for every target, each inside a
//! worker) reuse the workers the previous make started. A shell drops its
//! idle workers when its last make ends; a worker keeps its own until make
//! closes its pipe.

use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::Mutex;

use crate::shell::exec::{ChildStd, Shell};
use crate::shell::io::{Fd, FdTable};
use crate::sys;

struct Worker {
    child: sys::Child,
    /// Requests to the worker (its stdin).
    to: OwnedHandle,
    /// Statuses from the worker (its stdout).
    from: OwnedHandle,
    /// Set by the worker when a recipe has finished.
    done: OwnedHandle,
}

pub struct Pool {
    idle: Mutex<Vec<Worker>>,
}

static POOL: Pool = Pool { idle: Mutex::new(Vec::new()) };
static USERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A make using the process's pool; the last one to end in a shell process
/// lets the idle workers go.
pub struct PoolUse(());

impl PoolUse {
    pub fn new() -> PoolUse {
        USERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        PoolUse(())
    }
    pub fn pool(&self) -> &'static Pool {
        &POOL
    }
}

impl Drop for PoolUse {
    fn drop(&mut self) {
        if USERS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 && !sys::is_isolated() {
            let idle = std::mem::take(&mut *POOL.idle.lock().unwrap());
            drop(idle);
        }
    }
}

/// fd kinds in a request.
const FD_CLOSED: u8 = 0;
const FD_NULL: u8 = 1;
const FD_HANDLE: u8 = 2;

fn put_str(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(&(s.len() as u32).to_le_bytes());
    b.extend_from_slice(s.as_bytes());
}

fn write_all(h: sys::HANDLE, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        let n = sys::write(h, data)?;
        if n == 0 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        data = &data[n..];
    }
    Ok(())
}

fn read_exact(h: sys::HANDLE, buf: &mut [u8]) -> bool {
    let mut off = 0;
    while off < buf.len() {
        match sys::read(h, &mut buf[off..]) {
            Ok(n) if n > 0 => off += n,
            _ => return false,
        }
    }
    true
}

impl Pool {
    fn spawn() -> std::io::Result<Worker> {
        let exe = crate::shell::exec::global().exe.clone();
        let (req_r, req_w) = sys::pipe(65536)?;
        let (resp_r, resp_w) = sys::pipe(4096)?;
        let mut line = String::new();
        sys::quote_arg(&mut line, &exe.to_string_lossy(), false);
        line.push_str(" --make-worker");
        let err = sys::raw_std_handle(sys::STD_ERROR_HANDLE);
        let err = (!err.is_null() && err as isize != -1).then_some(err);
        let dir = exe.parent().unwrap_or(Path::new("C:\\")).to_path_buf();
        let child = sys::spawn(&sys::SpawnReq {
            app: &exe,
            cmdline: &line,
            env: None,
            cwd: &dir,
            stdin: Some(sys::raw(&req_r)),
            stdout: Some(sys::raw(&resp_w)),
            stderr: err,
            new_group: false,
        })?;
        drop((req_r, resp_w));
        let done = sys::event()?;
        let theirs = sys::dup_to(sys::raw(&child.handle), sys::raw(&done))?;
        write_all(sys::raw(&req_w), &(theirs as u64).to_le_bytes())?;
        Ok(Worker { child, to: req_w, from: resp_r, done })
    }

    /// Run a recipe in a worker; its status as the shell would report it.
    pub fn run(&self, sh: &mut Shell, script: &str, env: &[(String, String)], bash: bool, shellflags: &str) -> i32 {
        let ChildStd { handles, keep, threads } = match sh.child_std() {
            Ok(c) => c,
            Err(e) => {
                sh.error(format!("make worker: {}", qcore::strerror(&e)));
                return 127;
            }
        };
        let mut payload = Vec::with_capacity(4096);
        payload.push(bash as u8);
        put_str(&mut payload, shellflags);
        put_str(&mut payload, script);
        put_str(&mut payload, &sh.cwd.to_string_lossy());
        payload.extend_from_slice(&(env.len() as u32).to_le_bytes());
        for (k, v) in env {
            put_str(&mut payload, k);
            put_str(&mut payload, v);
        }
        // An idle worker may have gone away since; then start another.
        let mut tries = 0;
        let w = loop {
            tries += 1;
            let reused = self.idle.lock().unwrap().pop();
            let w = match reused {
                Some(w) => w,
                None => match Self::spawn() {
                    Ok(w) => w,
                    Err(e) => {
                        sh.error(format!("make worker: {}", qcore::strerror(&e)));
                        return 127;
                    }
                },
            };
            let mut msg = Vec::with_capacity(payload.len() + 32);
            msg.extend_from_slice(&((payload.len() + 27) as u32).to_le_bytes());
            let mut ok = true;
            for (i, h) in handles.iter().enumerate() {
                let (kind, v) = match h {
                    Some(h) => match sys::dup_to(sys::raw(&w.child.handle), *h) {
                        Ok(v) => (FD_HANDLE, v as u64),
                        Err(_) => {
                            ok = false;
                            (FD_CLOSED, 0)
                        }
                    },
                    None if matches!(sh.fds.get(i), Some(Fd::Null)) => (FD_NULL, 0),
                    None => (FD_CLOSED, 0),
                };
                msg.push(kind);
                msg.extend_from_slice(&v.to_le_bytes());
            }
            msg.extend_from_slice(&payload);
            if ok && write_all(sys::raw(&w.to), &msg).is_ok() {
                break w;
            }
            w.child.kill();
            if tries == 2 {
                sh.error("make worker: could not start a worker process".to_string());
                return 127;
            }
        };
        drop(keep);
        let cancel = qcore::cancel_flag();
        let hs = [sys::raw(&w.done), sys::raw(&w.child.handle)];
        let st = loop {
            match sys::wait_any(&hs, if cancel.is_some() { 50 } else { sys::INFINITE }) {
                Some(0) => {
                    let mut resp = [0u8; 5];
                    if read_exact(sys::raw(&w.from), &mut resp) {
                        let st = i32::from_le_bytes(resp[..4].try_into().unwrap());
                        // The worker retires after an interrupt.
                        if resp[4] == 0 {
                            self.idle.lock().unwrap().push(w);
                        }
                        break st;
                    }
                    break crashed(sh, &w);
                }
                Some(_) => break crashed(sh, &w),
                None => {
                    if cancel.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) {
                        w.child.kill();
                        break crashed(sh, &w);
                    }
                }
            }
        };
        for t in threads {
            let _ = t.join();
        }
        st
    }
}

/// The worker has ended in the middle of a recipe.
fn crashed(sh: &mut Shell, w: &Worker) -> i32 {
    let code = w.child.wait();
    let (st, msg) = sys::map_exit_code(code);
    if let Some(m) = msg {
        sh.error(format!("sh: {m} (exit code 0x{code:08X})"));
    }
    st
}

/// `qpsh --make-worker`: serve recipes until make closes the pipe.
pub fn worker_main() -> i32 {
    let ctl_in = sys::raw_std_handle(sys::STD_INPUT_HANDLE);
    let ctl_out = sys::raw_std_handle(sys::STD_OUTPUT_HANDLE);
    let err0 = sys::raw_std_handle(sys::STD_ERROR_HANDLE);
    // Nothing else may write to the status pipe or read the request pipe.
    let nul = match std::fs::OpenOptions::new().read(true).write(true).open("NUL") {
        Ok(f) => OwnedHandle::from(f),
        Err(_) => return 1,
    };
    let park = |nul: &OwnedHandle| {
        sys::set_std_handle(sys::STD_INPUT_HANDLE, sys::raw(nul));
        sys::set_std_handle(sys::STD_OUTPUT_HANDLE, sys::raw(nul));
        sys::set_std_handle(sys::STD_ERROR_HANDLE, err0);
    };
    park(&nul);
    let mut init = [0u8; 8];
    if !read_exact(ctl_in, &mut init) {
        return 0;
    }
    let done = u64::from_le_bytes(init) as usize as sys::HANDLE;
    loop {
        let mut len = [0u8; 4];
        if !read_exact(ctl_in, &mut len) {
            return 0;
        }
        let mut req = vec![0u8; u32::from_le_bytes(len) as usize];
        if !read_exact(ctl_in, &mut req) {
            return 0;
        }
        let Some((fds, bash, shellflags, script, cwd, env)) = parse(&req) else { return 1 };
        let st = {
            for (i, which) in [sys::STD_INPUT_HANDLE, sys::STD_OUTPUT_HANDLE, sys::STD_ERROR_HANDLE].into_iter().enumerate() {
                if let Some(Fd::Handle(h)) = fds.get(i) {
                    sys::set_std_handle(which, h.raw());
                }
            }
            let mut sh = Shell::from_env(&env, Path::new(&cwd), fds);
            if bash {
                sh.is_bash = true;
                sh.set_shell_vars();
            }
            sh.arg0 = "sh".into();
            crate::host::apply_shellflags(&mut sh, &shellflags);
            let st = sh.run_script(&script);
            park(&nul);
            drop(sh);
            crate::shell::exec::flush_pending_io();
            st
        };
        let retire = qcore::INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst);
        sys::set_event(done);
        let mut resp = st.to_le_bytes().to_vec();
        resp.push(retire as u8);
        if write_all(ctl_out, &resp).is_err() || retire {
            return 0;
        }
    }
}

type Request = (FdTable, bool, String, String, String, Vec<(String, String)>);

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.p..self.p + n)?;
        self.p += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

fn parse(req: &[u8]) -> Option<Request> {
    let mut r = Reader { b: req, p: 0 };
    let mut fds = FdTable { fds: Vec::new() };
    for i in 0..3 {
        let kind = r.take(1)?[0];
        let v = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
        let fd = match kind {
            FD_NULL => Some(Fd::Null),
            // SAFETY: make duplicated this handle into this process for us.
            FD_HANDLE => Some(Fd::from_handle(unsafe { OwnedHandle::from_raw_handle(v as usize as RawHandle) })),
            _ => None,
        };
        fds.set(i, fd);
    }
    let bash = r.take(1)?[0] != 0;
    let shellflags = r.string()?;
    let script = r.string()?;
    let cwd = r.string()?;
    let n = r.u32()?;
    let mut env = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let k = r.string()?;
        let v = r.string()?;
        env.push((k, v));
    }
    Some((fds, bash, shellflags, script, cwd, env))
}
