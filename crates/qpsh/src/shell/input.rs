//! A script that comes in on standard input: `generate | qpsh`, `bash -s <
//! file`, or a program that keeps a shell open and sends it commands. Each
//! command runs as soon as it is there, and what it reads from its own
//! standard input is what follows it in the script, as in bash.

use super::exec::{decode_script, Shell};
use super::io::{Fd, HandleFd};
use super::parser::Parser;
use crate::sys;
use std::sync::Arc;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFilePointerEx(h: sys::HANDLE, dist: i64, newpos: *mut i64, method: u32) -> i32;
}

/// Standard input, looked at without taking anything from the commands that
/// share it.
struct Input {
    fd: Option<Fd>,
    kind: Kind,
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    /// A file, or text in memory: all of it can be seen.
    Whole,
    /// What waits in a pipe can be seen.
    Pipe,
    /// A byte is there once it is taken.
    Other,
}

fn seek(h: &HandleFd, by: i64) -> Option<i64> {
    let mut at = 0i64;
    // SAFETY: a valid handle, and a place for the result.
    (unsafe { SetFilePointerEx(h.raw(), by, &mut at, 1) } != 0).then_some(at)
}

impl Input {
    fn new(fd: Option<&Fd>) -> Input {
        let fd = fd.map(Fd::source);
        let kind = match &fd {
            Some(Fd::Handle(h)) if h.console => Kind::Other,
            Some(Fd::Handle(h)) if sys::is_pipe(h.raw()) => Kind::Pipe,
            Some(Fd::Handle(h)) if seek(h, 0).is_none() => Kind::Other,
            _ => Kind::Whole,
        };
        Input { fd, kind }
    }

    /// `exec < file` gave the shell another standard input.
    fn is(&self, fd: Option<&Fd>) -> bool {
        match (&self.fd, fd.map(Fd::source)) {
            (Some(Fd::Handle(a)), Some(Fd::Handle(b))) => Arc::ptr_eq(a, &b),
            (Some(Fd::Data(a)), Some(Fd::Data(b))) => Arc::ptr_eq(a, &b),
            (Some(Fd::Null), Some(Fd::Null)) | (None, None) => true,
            _ => false,
        }
    }

    /// What is there to read, not taken.
    fn look(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match &self.fd {
            Some(Fd::Data(d)) => out.extend_from_slice(&d.data[(*d.pos.lock().unwrap()).min(d.data.len())..]),
            Some(Fd::Handle(h)) if self.kind == Kind::Whole => {
                let mut block = vec![0u8; 1 << 16];
                while let Ok(n @ 1..) = sys::read(h.raw(), &mut block) {
                    out.extend_from_slice(&block[..n]);
                }
                seek(h, -(out.len() as i64));
            }
            Some(Fd::Handle(h)) if self.kind == Kind::Pipe => {
                out.resize(sys::pipe_available(h.raw()).unwrap_or(0) as usize, 0);
                let n = if out.is_empty() { 0 } else { sys::pipe_peek(h.raw(), &mut out) };
                out.truncate(n);
            }
            _ => {}
        }
        out
    }

    fn take(&self, n: usize) {
        match &self.fd {
            Some(Fd::Data(d)) => {
                let mut pos = d.pos.lock().unwrap();
                *pos = (*pos + n).min(d.data.len());
            }
            Some(Fd::Handle(h)) if self.kind == Kind::Whole => {
                seek(h, n as i64);
            }
            Some(Fd::Handle(h)) => {
                let mut small = [0u8; 256];
                let mut large = Vec::new();
                let block = if n <= small.len() {
                    &mut small[..]
                } else {
                    large.resize(n.min(1 << 16), 0);
                    &mut large[..]
                };
                let mut left = n;
                while left > 0 {
                    let part = left.min(block.len());
                    match sys::read(h.raw(), &mut block[..part]) {
                        Ok(n @ 1..) => left -= n,
                        _ => break,
                    }
                }
            }
            _ => {}
        }
    }

    /// The next byte, taken; None at the end.
    fn wait(&self) -> Option<u8> {
        let Some(Fd::Handle(h)) = &self.fd else { return None };
        let mut b = [0u8];
        matches!(sys::read(h.raw(), &mut b), Ok(1..)).then_some(b[0])
    }

    /// Where a file is, to notice what a command took.
    fn place(&self) -> i64 {
        match &self.fd {
            Some(Fd::Data(d)) => *d.pos.lock().unwrap() as i64,
            Some(Fd::Handle(h)) => seek(h, 0).unwrap_or(0),
            _ => 0,
        }
    }

    /// `rest` still comes next.
    fn still(&self, place: i64, rest: &[u8]) -> bool {
        match self.kind {
            Kind::Whole => self.place() == place,
            // (Its beginning tells: looking at all of it after each command
            // would take longer than most of them.)
            Kind::Pipe => {
                let Some(Fd::Handle(h)) = &self.fd else { return true };
                let mut first = [0u8; 1024];
                let n = rest.len().min(first.len());
                n == 0 || (sys::pipe_available(h.raw()).is_some_and(|a| a as usize >= rest.len()) && sys::pipe_peek(h.raw(), &mut first[..n]) == n && first[..n] == rest[..n])
            }
            Kind::Other => true,
        }
    }
}

impl Shell {
    /// Run the script on standard input to its end.
    pub fn run_stdin(&mut self) -> i32 {
        let mut input = Input::new(self.fds.get(0));
        // The beginning of a command, taken already, and the line it is on.
        let mut held: Vec<u8> = Vec::new();
        let mut line = 1;
        let mut ended = false;
        'input: loop {
            if !input.is(self.fds.get(0)) {
                input = Input::new(self.fds.get(0));
                (held, line, ended) = (Vec::new(), 1, false);
            }
            let whole = ended || input.kind == Kind::Whole;
            // How much of the text was taken, and how much of it ran.
            let (mut taken, mut used) = (held.len(), 0);
            let mut text = std::mem::take(&mut held);
            text.extend_from_slice(&input.look());
            let lines = if whole { text.len() } else { text.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1) };
            let src = decode_script(text[..lines].to_vec());
            let starts: Vec<usize> = std::iter::once(0).chain((0..lines).filter(|&i| text[i] == b'\n').map(|i| i + 1)).collect();
            let start = |l: u32| starts[((l - line) as usize).min(starts.len() - 1)];
            let mut p = Parser::new(&src, line);
            // (A here-document that isn't all there yet is no error.)
            p.interactive = !whole;
            while lines > 0 {
                if self.opts.expand_aliases {
                    p.set_aliases(Some(self.aliases.clone()));
                }
                p.posix = self.opts.posix;
                let next = p.parse_next();
                // `a \` goes on, too.
                let open = matches!(&next, Err(e) if e.incomplete) || (p.at_eof() && src.ends_with("\\\n"));
                if open && !whole {
                    break;
                }
                self.warnings(&mut p);
                let shown = used;
                used = if p.at_eof() { lines } else { start(p.line) };
                let stop = match next {
                    Ok(None) => break,
                    Ok(Some(node)) => {
                        input.take(used.saturating_sub(taken));
                        taken = taken.max(used);
                        let place = input.place();
                        if self.opts.verbose {
                            let _ = std::io::Write::write_all(&mut self.stderr(), &text[shown..used]);
                        }
                        self.commands += 1;
                        let stop = !self.opts.noexec && self.run_top(&node);
                        if !stop && (!input.is(self.fds.get(0)) || !input.still(place, &text[taken..])) {
                            // The command read some of what follows it.
                            held = text[used..taken].to_vec();
                            line = p.line;
                            continue 'input;
                        }
                        stop
                    }
                    Err(e) => {
                        self.lineno = e.line;
                        self.syntax_error(&e, &src, line);
                        self.status = if e.recover { 1 } else { 2 };
                        if e.recover {
                            p.skip_line();
                        }
                        !e.recover
                    }
                };
                if stop {
                    break 'input;
                }
            }
            if whole {
                break;
            }
            input.take(text.len() - taken);
            line += text[..used].iter().filter(|&&c| c == b'\n').count() as u32;
            held = text.split_off(used);
            loop {
                match input.wait() {
                    Some(b) => held.push(b),
                    None => ended = true,
                }
                // (A pipe shows the rest of the line.)
                if ended || input.kind == Kind::Pipe || held.last() == Some(&b'\n') {
                    break;
                }
            }
        }
        self.end_script()
    }
}
