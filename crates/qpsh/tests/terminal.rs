//! The interactive shell in a pseudo console: what a terminal gets from it.

use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type H = *mut c_void;

#[repr(C)]
struct StartupInfoEx {
    cb: u32,
    reserved: [H; 3],
    sizes: [u32; 7],
    flags: u32,
    show: [u16; 2],
    reserved2: H,
    std: [H; 3],
    attributes: H,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePseudoConsole(size: u32, input: H, output: H, flags: u32, pc: *mut H) -> i32;
    fn ClosePseudoConsole(pc: H);
    fn InitializeProcThreadAttributeList(l: H, n: u32, flags: u32, size: *mut usize) -> i32;
    fn UpdateProcThreadAttribute(l: H, flags: u32, a: usize, v: H, n: usize, prev: H, ret: H) -> i32;
    fn CreateProcessW(app: *const u16, cmd: *mut u16, a: H, b: H, inherit: i32, flags: u32, env: *const u16, dir: *const u16, si: *mut StartupInfoEx, pi: *mut [usize; 3]) -> i32;
    fn WaitForSingleObject(h: H, ms: u32) -> u32;
    fn TerminateProcess(h: H, code: u32) -> i32;
}

struct Terminal {
    pc: H,
    input: std::io::PipeWriter,
    screen: Arc<Mutex<Vec<u8>>>,
    process: OwnedHandle,
}

impl Terminal {
    /// `qpsh --norc` in a terminal of 60 columns, in `dir`.
    fn start(dir: &std::path::Path, env: &[(&str, &str)]) -> Terminal {
        let (in_r, input) = std::io::pipe().unwrap();
        let (mut out_r, out_w) = std::io::pipe().unwrap();
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let mut vars: Vec<(String, String)> = std::env::vars().filter(|(k, _)| !["TERM", "PS1", "PROMPT_COMMAND", "QPSH_TITLE"].contains(&k.as_str())).collect();
        vars.push(("HISTFILE".into(), dir.join("history").display().to_string()));
        vars.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let block: Vec<u16> = vars.iter().flat_map(|(k, v)| wide(&format!("{k}={v}"))).chain([0]).collect();
        let exe = std::env::var("QPSH_EXE").unwrap_or(env!("CARGO_BIN_EXE_qpsh").into());
        let mut cmd = wide(&format!("\"{exe}\" --norc"));
        // SAFETY: the structures outlive the calls that use them.
        unsafe {
            let mut pc = std::ptr::null_mut();
            assert_eq!(CreatePseudoConsole(60 | 25 << 16, in_r.as_raw_handle(), out_w.as_raw_handle(), 0, &mut pc), 0);
            let mut n = 0;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut n);
            let mut list = vec![0usize; n.div_ceil(8)];
            assert_ne!(InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), 1, 0, &mut n), 0);
            assert_ne!(UpdateProcThreadAttribute(list.as_mut_ptr().cast(), 0, 0x20016, pc, size_of::<H>(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            let mut si: StartupInfoEx = std::mem::zeroed();
            si.cb = size_of::<StartupInfoEx>() as u32;
            si.flags = 0x100;
            si.attributes = list.as_mut_ptr().cast();
            let mut pi = [0usize; 3];
            // EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT
            let ok = CreateProcessW(std::ptr::null(), cmd.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), 0, 0x80400, block.as_ptr(), wide(&dir.display().to_string()).as_ptr(), &mut si, &mut pi);
            assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
            drop(OwnedHandle::from_raw_handle(pi[1] as H));
            let screen = Arc::new(Mutex::new(Vec::new()));
            let s = screen.clone();
            std::thread::spawn(move || {
                let mut b = [0u8; 4096];
                while let Ok(n @ 1..) = out_r.read(&mut b) {
                    s.lock().unwrap().extend_from_slice(&b[..n]);
                }
            });
            Terminal { pc, input, screen, process: OwnedHandle::from_raw_handle(pi[0] as H) }
        }
    }

    /// Type `keys` and return what comes until `end` is there.
    fn send(&mut self, keys: &str, end: &str) -> String {
        self.input.write_all(keys.as_bytes()).unwrap();
        let t = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(5));
            let all = String::from_utf8_lossy(&self.screen.lock().unwrap()).into_owned();
            if let Some(i) = all.find(end) {
                self.screen.lock().unwrap().drain(..i + end.len());
                return all[..i + end.len()].replace("\x1b\\", "<ST>").replace('\x07', "<BEL>").replace("\x1b]", "<OSC>").replace('\x1b', "<ESC>");
            }
            assert!(t.elapsed().as_secs() < 20, "no {end:?} in {all:?}");
        }
    }

    fn wait(&self) {
        // SAFETY: the process handle is open.
        assert_eq!(unsafe { WaitForSingleObject(self.process.as_raw_handle(), 10000) }, 0, "still running");
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: both are open; ends the reading thread too.
        unsafe {
            TerminateProcess(self.process.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), 10000);
            ClosePseudoConsole(self.pc);
        }
    }
}

/// The lines on a screen of 60 columns after `out`, which has only what
/// the line editor uses, or a Windows that redraws the screen itself.
fn show(out: &str) -> Vec<String> {
    let mut rows: Vec<Vec<char>> = vec![Vec::new()];
    let (mut r, mut c): (usize, usize) = (0, 0);
    let mut it = out.replace("\x1b\\", "\x07").replace("<ST>", "\x07").replace("<BEL>", "\x07").replace("<OSC>", "\x1b]").replace("<ESC>", "\x1b").chars().collect::<Vec<_>>().into_iter();
    while let Some(ch) = it.next() {
        match ch {
            '\r' => c = 0,
            '\n' => r += 1,
            '\x08' => c = c.min(59).saturating_sub(1),
            '\x1b' => match it.next() {
                Some(']') => while it.next().is_some_and(|x| x != '\x07') {},
                _ => {
                    let mut n = String::new();
                    let end = loop {
                        match it.next().unwrap() {
                            x @ ('0'..='9' | '?' | ';') => n.push(x),
                            x => break x,
                        }
                    };
                    let k = n.parse().unwrap_or(1);
                    rows.resize_with(rows.len().max(r + 1), Vec::new);
                    match end {
                        'H' => {
                            let (y, x) = n.split_once(';').unwrap_or((&n, "1"));
                            (r, c) = (y.parse().unwrap_or(1) - 1, x.parse().unwrap_or(1) - 1);
                        }
                        'G' => c = k - 1,
                        'D' => c = c.min(59).saturating_sub(k),
                        'K' => rows[r].truncate(c),
                        'X' => {
                            let end = rows[r].len().min(c + k);
                            rows[r].iter_mut().take(end).skip(c).for_each(|x| *x = ' ');
                        }
                        'A' => r -= k,
                        'B' => r += k,
                        'C' => c = (c + k).min(59),
                        'J' => {
                            rows.truncate(r + 1);
                            if r < rows.len() {
                                rows[r].truncate(c);
                            }
                        }
                        _ => {}
                    }
                }
            },
            ch => {
                if c == 60 {
                    (r, c) = (r + 1, 0);
                }
                rows.resize_with(rows.len().max(r + 1), Vec::new);
                let len = rows[r].len().max(c + 1);
                rows[r].resize(len, ' ');
                rows[r][c] = ch;
                c += 1;
            }
        }
        rows.resize_with(rows.len().max(r + 1), Vec::new);
    }
    while rows.len() > r + 1 && rows.last().is_some_and(|l| l.iter().all(|x| *x == ' ')) {
        rows.pop();
    }
    let mut v: Vec<String> = rows.into_iter().map(|l| l.into_iter().collect::<String>().trim_end().to_string()).collect();
    v.push(format!("cursor {r},{c}"));
    v
}

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("qpsh-terminal-{name}-{}", std::process::id()));
    std::fs::create_dir_all(d.join("sub")).unwrap();
    d
}

const READY: &str = "\x1b]133;B\x1b\\";

/// Does Windows draw the screen anew for the terminal, as it did until 2025? The
/// tests that look at each byte are for a Windows that passes on what qpsh writes.
fn redrawn() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        let d = temp("redrawn");
        let mut t = Terminal::start(&d, &[("PS1", "$ ")]);
        // (Its 25 lines, though qpsh has written one.)
        let r = t.send("", READY).matches("\r\n").count() > 10;
        drop(t);
        let _ = std::fs::remove_dir_all(&d);
        if r {
            eprintln!("skipped: this Windows redraws what a program writes to a terminal");
        }
        r
    })
}

#[test]
fn title_and_marks() {
    if redrawn() {
        return;
    }
    let d = temp("title");
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("PS0", "[start]"), ("QPSH_TITLE", "T \\W")]);
    let place = |p: &std::path::Path| {
        let p = p.display().to_string();
        format!("<OSC>9;9;\"{p}\"<ST><OSC>7;file:///{}<ST>", p.replace('\\', "/"))
    };
    let name = d.file_name().unwrap().to_str().unwrap().to_string();
    let prompt = "<OSC>133;A<ST>$ <OSC>133;B<ST>";
    let s = t.send("", READY);
    assert!(s.contains(&format!("<OSC>2;T {name}<ST>{}", place(&d))) && s.ends_with(prompt) && !s.contains("133;D"), "{s}");
    let s = t.send("cd sub; echo hi; false\r", READY);
    assert!(s.contains(&format!("\r\n<OSC>133;C<ST><OSC>2;cd sub; echo hi; false - T {name}<ST>[start]hi\r\n<OSC>133;D;1<ST><OSC>2;T sub<ST>{}", place(&d.join("sub")))) && s.ends_with(prompt), "{s}");
    // Nothing was run.
    let s = t.send("\r", READY);
    assert!(s.contains("\r\n<OSC>133;D<ST><OSC>2;T sub") && !s.contains("133;C") && s.ends_with(prompt), "{s}");
    // The user's own title is the last one.
    let s = t.send("PROMPT_COMMAND='printf \"\\e]2;mine\\a\"'\r", READY);
    assert!(s.find("2;mine<").unwrap() > s.rfind("2;T sub").unwrap(), "{s}");
    let s = t.send("QPSH_OSC=0 PROMPT_COMMAND=\r", "\x1b[J$ ");
    let s = s + &t.send("echo a\r", "a\r\n\r\x1b[J$ ");
    assert!(!s.split_once("133;C").unwrap().1.contains("133;"), "{s}");
    // The title from before comes back at the end.
    t.send("exit\r", "\n");
    t.wait();
    std::thread::sleep(Duration::from_millis(100));
    let s = String::from_utf8_lossy(&t.screen.lock().unwrap()).to_lowercase();
    assert!(s.contains("qpsh.exe"), "{s:?}");
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// The line editor draws only what changed: the screen must be the same.
#[test]
fn editing() {
    let d = temp("edit");
    let mut t = Terminal::start(&d, &[("PS1", "head\n$ ")]);
    let start = t.send("", READY);
    let start = start[start.rfind("<OSC>133;A").unwrap()..].to_string();
    let mut all = start.clone();
    // `keys`, then what the screen and the cursor's place must be.
    let mut check = |t: &mut Terminal, keys: &str, want: &[&str]| {
        t.input.write_all(keys.as_bytes()).unwrap();
        let mut got = Vec::new();
        for _ in 0..400 {
            std::thread::sleep(Duration::from_millis(5));
            let new = std::mem::take(&mut *t.screen.lock().unwrap());
            all.push_str(&String::from_utf8_lossy(&new));
            got = show(&all);
            if got == want {
                return;
            }
        }
        panic!("{keys:?}\ngot  {got:?}\nwant {want:?}\n{:?}", &all[all.len().saturating_sub(400)..]);
    };
    let (left, home, end, del) = ("\x1b[D", "\x1b[H", "\x1b[F", "\x1b[3~");
    check(&mut t, "echo abc", &["head", "$ echo abc", "cursor 1,10"]);
    check(&mut t, &left.repeat(2), &["head", "$ echo abc", "cursor 1,8"]);
    check(&mut t, "XY", &["head", "$ echo aXYbc", "cursor 1,10"]);
    check(&mut t, "\x7f", &["head", "$ echo aXbc", "cursor 1,9"]);
    check(&mut t, &del.repeat(2), &["head", "$ echo aX", "cursor 1,9"]);
    // Exactly the width, one more, and back.
    let x = "x".repeat(51);
    let full = format!("$ echo aX{x}");
    check(&mut t, &x, &["head", &full, "", "cursor 2,0"]);
    check(&mut t, "yz", &["head", &full, "yz", "cursor 2,2"]);
    check(&mut t, home, &["head", &full, "yz", "cursor 1,2"]);
    let moved = format!("$ Aecho aX{}", &x[1..]);
    check(&mut t, "A", &["head", &moved, "xyz", "cursor 1,3"]);
    check(&mut t, "\x7f", &["head", &full, "yz", "cursor 1,2"]);
    check(&mut t, end, &["head", &full, "yz", "cursor 2,2"]);
    check(&mut t, "\x7f\x7f", &["head", &full, "", "cursor 2,0"]);
    check(&mut t, "\x7f", &["head", &full[..59], "cursor 1,59"]);
    // Ctrl-U, a search that is given up, and running the line.
    check(&mut t, "\x15echo run", &["head", "$ echo run", "cursor 1,10"]);
    check(&mut t, "\x12q", &["head", "(failed reverse-i-search)'q':", "cursor 1,30"]);
    check(&mut t, "\x07", &["head", "$ echo run", "cursor 1,10"]);
    check(&mut t, "\r", &["head", "$ echo run", "run", "head", "$", "cursor 4,2"]);
    check(&mut t, "\x12un", &["head", "$ echo run", "run", "head", "(reverse-i-search)'un': echo run", "cursor 4,30"]);
    check(&mut t, "\r", &["head", "$ echo run", "run", "head", "$ echo run", "run", "head", "$", "cursor 7,2"]);
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Links from `ls`, sequences a command prints, and what `less -R` lets
/// through of a file's.
#[test]
fn links_and_less() {
    if redrawn() {
        return;
    }
    let d = temp("links");
    std::fs::write(d.join("a b.txt"), "x \x1b]8;;http://x/\x1b\\link\x1b]8;;\x1b\\ \x1b[31mred\x1b[m \x1b]0;evil\x07 end\n".repeat(60)).unwrap();
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("LESS", "")]);
    t.send("", READY);
    let s = t.send("ls --hyperlink=auto *.txt\r", READY);
    let url = format!("file:///{}/a%20b.txt", d.display().to_string().replace('\\', "/"));
    assert!(s.contains(&format!("<OSC>8;;{url}<BEL>'a b.txt'<OSC>8;;<BEL>")), "{s}");
    let s = t.send("printf '\\e]0;own\\a'\r", READY);
    assert!(s.contains("<OSC>0;own<BEL>"), "{s}");
    let s = t.send("less -R 'a b.txt'\r", "a b.txt\x1b[0m");
    assert!(s.contains("x <OSC>8;;http://x/<ST>link<OSC>8;;<ST> <ESC>[31mred<ESC>[m ESC]0;evil? end"), "{s}");
    t.send("q", READY);
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A quiet `configure` shows the line it is at, and removes it again; make
/// counts recipes that print by themselves (`@echo CC ...`).
#[test]
fn progress() {
    if redrawn() {
        return;
    }
    let d = temp("progress");
    std::fs::write(
        d.join("configure"),
        "#!/bin/sh\n# checks\nn=0\nwhile [ $n -lt 24 ]; do\n  n=$((n + 1)); sleep 0.1\ndone\necho found\necho again\n",
    )
    .unwrap();
    std::fs::write(
        d.join("Makefile"),
        "Q = @\nall: a.o b.o\n\t@echo linked\n%.o:\n\t$(Q)echo \"CC $@\"\n\t@touch $@\nhelp:\n\t@echo targets: all\n.PHONY: all help\n",
    )
    .unwrap();
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0")]);
    t.send("", "$ ");
    let s = t.send("./configure\r", "again\r\n");
    let at = s.find("configure: line 5 of 8").unwrap_or_else(|| panic!("no progress: {s}"));
    let found = s.find("found\r\n").unwrap();
    // It is gone before the script's own output.
    assert!(at < found && s[..found].ends_with("\r<ESC>[K"), "{s:?}");
    // Not in what goes into a file.
    let s = t.send("QPSH_PROGRESS=0 ./configure > log; cat log\r", "again\r\n");
    assert!(!s.contains("line 5 of"), "{s:?}");
    let s = t.send("make\r", "linked\r\n");
    assert!(s.contains("<ESC>[1;34m[1/3]<ESC>[0m <ESC>[36mCC<ESC>[0m a.o") && s.contains("[1/3]") && s.contains("[2/3]") && !s.contains("[3/3]"), "{s:?}");
    let s = t.send("make help; echo end\r", "\nend\r\n");
    assert!(s.contains("targets: all") && !s.contains("/1]"), "{s:?}");
    // Commands, warnings, errors and the end in colour, unless NO_COLOR is set.
    std::fs::write(d.join("c.mk"), "$(warning careful)\nall: x.o\n\t-false\n\tfalse\nx.o:\n\tcat < /dev/null -o x.o; true\n").unwrap();
    let s = t.send("make -f c.mk; echo end\r", "\nend\r\n");
    for part in [
        "c.mk:1: careful\r\n",
        "<ESC>[1;34m[1/2]<ESC>[0m <ESC>[36mcat<ESC>[0m < /dev/null -o <ESC>[1mx.o<ESC>[0m; <ESC>[36mtrue<ESC>[0m\r\n",
        "<ESC>[1;34m[2/2]<ESC>[0m <ESC>[36mfalse<ESC>[0m\r\n",
        "make: <ESC>[33m[c.mk:3: all] Error 1 (ignored)<ESC>[0m\r\n",
        "make: <ESC>[1;31m*** [c.mk:4: all] Error 1<ESC>[0m\r\n",
        "<ESC>[1;31mmake: target failed: all<ESC>[0m <ESC>[2m(2 recipes run in ",
    ] {
        assert!(s.contains(part), "{part:?} isn't in {s:?}");
    }
    let s = t.send("make -f c.mk x.o; echo end\r", "\nend\r\n");
    assert!(s.contains("<ESC>[32mmake: 1 recipe run<ESC>[0m <ESC>[2min "), "{s:?}");
    let s = t.send("NO_COLOR=1 make -f c.mk 2>&1; echo end\r", "\nend\r\n");
    assert!(s.contains("[1/2] cat < /dev/null -o x.o; true\r\n") && s.contains("make: *** [c.mk:4: all] Error 1\r\n") && !s.contains("m["), "{s:?}");
    // Errors in a file have none.
    let s = t.send("make -f c.mk 2> log; grep -c '\\*\\*\\* .c.mk:4: all. Error 1$' log; echo end\r", "\nend\r\n");
    assert!(s.contains("\r\n1\r\nend"), "{s:?}");
    // Here it goes on with other files after an error, but not with -S or in a pipe.
    std::fs::write(d.join("e.mk"), ".PHONY: all\nall: x1.o x2.o x3.o\n%.o:\n\t@echo CC $@; test $@ != x1.o && touch $@\n").unwrap();
    let s = t.send("NO_COLOR=1 make -S -f e.mk; echo end\r", "\nend\r\n");
    assert!(s.contains("CC x1.o") && !s.contains("CC x2.o") && !s.contains("went on"), "{s:?}");
    let s = t.send("make -f e.mk | cat; echo end\r", "\nend\r\n");
    assert!(s.contains("CC x1.o") && !s.contains("CC x2.o"), "{s:?}");
    let s = t.send("NO_COLOR=1 make -f e.mk; echo end\r", "\nend\r\n");
    assert!(s.contains("CC x3.o") && s.contains("make: target failed: x1.o (3 recipes run in ") && s.contains("make: went on with 2 more recipes that don't need it; the next make does the rest\r\n"), "{s:?}");
    // Piped, make's output is as it always was.
    let s = t.send("rm *.o; make | cat; echo end\r", "\nend\r\n");
    assert!(s.contains("\nCC a.o\r\nCC b.o\r\nlinked") && !s.contains("/3]"), "{s:?}");
    t.send("exit\r", "\n");
    t.wait();
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// The command line in colours: only what gets another colour is drawn again.
#[test]
fn highlighting() {
    if redrawn() {
        return;
    }
    let d = temp("colors");
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0"), ("QPSH_HIGHLIGHT", "string=95"), ("NO_COLOR", "")]);
    t.send("", "$ ");
    // `echo` is a command with its last letter, and the word is drawn anew.
    assert_eq!(t.send("ech", "h"), "ech");
    assert_eq!(t.send("o", "\x1b[m"), "\r<ESC>[2C<ESC>[32mecho<ESC>[m");
    assert_eq!(t.send(" ", " "), " ");
    assert_eq!(t.send("'", "\x1b[m"), "<ESC>[95m'<ESC>[m");
    assert_eq!(t.send("a", "\x1b[m"), "<ESC>[95ma<ESC>[m");
    assert_eq!(t.send("\x15", "\x1b[J"), "\r<ESC>[2C<ESC>[J");
    // Without colours when the user doesn't want any.
    t.send("QPSH_HIGHLIGHT=0\r", "$ ");
    let s = t.send("echo a\r", "a\r\n\r\x1b[J$ ");
    assert!(!s.contains("[32m"), "{s}");
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// From a key to what it changes on the screen, and how long a pasted line takes:
/// `QPSH_EXE=... cargo test --release -p qpsh --test terminal typing -- --ignored --nocapture`
#[test]
#[ignore]
fn typing_speed() {
    let d = temp("speed");
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0")]);
    t.send("", "$ ");
    std::thread::sleep(Duration::from_millis(500));
    let line = "for f in *.c; do gcc -O2 -c \"$f\" -o \"${f%.c}.o\" && echo \"$(date) done: $f\" >> build.log; done | grep -v 'x y'";
    let empty = |t: &Terminal| {
        std::thread::sleep(Duration::from_millis(30));
        t.screen.lock().unwrap().clear();
    };
    let mut keys: Vec<f64> = Vec::new();
    for _ in 0..3 {
        for c in line.chars() {
            empty(&t);
            let t0 = Instant::now();
            t.input.write_all(c.to_string().as_bytes()).unwrap();
            while t.screen.lock().unwrap().is_empty() {
                std::hint::spin_loop();
            }
            keys.push(t0.elapsed().as_secs_f64() * 1e6);
        }
        t.input.write_all(b"\x15").unwrap();
    }
    keys.sort_by(|a, b| a.total_cmp(b));
    let mut pastes: Vec<f64> = Vec::new();
    for _ in 0..9 {
        empty(&t);
        let text = format!("{}\u{25a0}", &line.repeat(20)[..2000]);
        let t0 = Instant::now();
        t.input.write_all(text.as_bytes()).unwrap();
        while !t.screen.lock().unwrap().windows(3).any(|w| w == "\u{25a0}".as_bytes()) {
            std::hint::spin_loop();
        }
        pastes.push(t0.elapsed().as_secs_f64() * 1e3);
        t.input.write_all(b"\x15").unwrap();
    }
    pastes.sort_by(|a, b| a.total_cmp(b));
    eprintln!("a key: {:.0} us (9 of 10 within {:.0} us); 2000 characters pasted: {:.1} ms", keys[keys.len() / 2], keys[keys.len() * 9 / 10], pastes[pastes.len() / 2]);
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Nothing is built from source without a yes, and Enter is a no.
#[test]
fn organic_asks() {
    if redrawn() {
        return;
    }
    let d = temp("organic");
    let toml = "[source]\nx = \"https://127.0.0.1:9/x/x-1.2.tar.gz\"\n";
    std::fs::write(d.join("organic.toml"), toml).unwrap();
    let home = d.join("home").display().to_string();
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0"), ("ORGANIC_HOME", &home), ("ORGANIC_AUTO", "0")]);
    t.send("", "$ ");
    for answer in ["\r", "n\r", "what\r"] {
        let s = t.send("organic sync\r", "[y/N] ");
        assert!(s.contains("  x 1.2, from organic.toml\r\n      https://127.0.0.1:9/x/x-1.2.tar.gz\r\n") && s.contains("Build them? [y/N] "), "{s:?}");
        t.send(answer, "nothing was changed\r\n");
        t.send("", "$ ");
    }
    // A yes goes on, here to an address where nobody answers.
    t.send("organic sync\r", "[y/N] ");
    let s = t.send("y\r", "could not build x");
    assert!(s.contains("building x 1.2"), "{s:?}");
    assert_eq!(std::fs::read_to_string(d.join("organic.toml")).unwrap(), toml);
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A `!` in a heredoc is no history, as in bash, and a program of Windows
/// finds the file that was written to /tmp.
#[test]
fn heredocs_keep_their_text() {
    if redrawn() {
        return;
    }
    let d = temp("heredoc");
    let tmp = d.join("tmp").display().to_string();
    std::fs::create_dir_all(&tmp).unwrap();
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("PS2", "> "), ("QPSH_OSC", "0"), ("QPSH_TMP", &tmp)]);
    t.send("", "$ ");
    t.send("cat > /tmp/patch.py <<'PY'\r", "> ");
    t.send("if !GetFileSizeEx(x) and !read_u32: say('it''s', \"!!\")\r", "> ");
    t.send("PY\r", "$ ");
    let s = t.send("findstr.exe GetFile /tmp/patch.py | cat -A; echo \"=$?\"\r", "=0");
    assert!(s.contains("if !GetFileSizeEx(x) and !read_u32: say('it''s', \"!!\")$\r\n"), "{s:?}");
    assert!(d.join("tmp/patch.py").is_file());
    let s = t.send("echo ${!PS1*} !cat:0\r", "PS1 cat\r\n");
    assert!(!s.contains("not found"), "{s:?}");
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Paths and variables as PowerShell has them, at the prompt.
#[test]
fn words_from_windows() {
    if redrawn() {
        return;
    }
    let d = temp("windows-words");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    let w = d.display().to_string().replace('/', "\\");
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0")]);
    t.send("", "$ ");
    let s = t.send(&format!("cd {w}\\sub && echo \"<${{PWD##*/}}>\"\r"), "<sub>");
    assert!(!s.contains("No such file"), "{s:?}");
    t.send("$env:FOO = \"bar\"; echo \"<$env:FOO>\"\r", "<bar>");
    t.send("Get-ChildItem\r", "here it is ls\r\n");
    t.send("history | tail -n 3 | head -n 1 | cut -c8-16\r", "\n$env:FOO \r\n");
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// The same for a perl that a script needs, whatever its input and output are.
#[test]
fn perl_is_asked_for() {
    if redrawn() {
        return;
    }
    let d = temp("perl");
    let home = d.join("home").display().to_string();
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0"), ("ORGANIC_HOME", &home), ("PATH", "C:/Windows/System32"), ("QPSH_AUTO_PERL", "")]);
    t.send("", "$ ");
    let q = "Get it from conda-forge, for all your projects? [y/N] ";
    t.send("echo x | perl -v > out 2> err < /dev/null; cat err\r", q);
    // Not asked twice.
    let s = t.send("\r", "perl: command not found\r\n");
    let s = s + &t.send("perl -v\r", "perl: command not found\r\n");
    assert!(!s.contains("[y/N]") && !d.join("home").exists(), "{s:?}");
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}

/// `tail -f log | grep x`: a filter that writes to a terminal shows each line
/// when it comes, not when its input ends.
#[test]
fn filters_show_lines_at_once() {
    if redrawn() {
        return;
    }
    let d = temp("filters");
    let mut t = Terminal::start(&d, &[("PS1", "$ "), ("QPSH_OSC", "0")]);
    t.send("", "$ ");
    t.send("slow() { printf '%s\\n' ab''ba; sleep 0.6; printf '%s\\n' od''do; }\r", "$ ");
    let mut late = Vec::new();
    for filter in [
        "cat", "grep '[a-z]'", "grep -v x", "grep -o '[a-z]*'", "sed s/x/y/", "sed -n p", "awk '{ print }'", "awk '{ printf \"%s\\n\", $0 }'", "tr x y", "cut -c1-9", "cut -d, -f1", "uniq", "nl", "head -n 5", "tail -n +1", "paste -", "expand", "fold", "rev", "tee log",
        "xargs -n1 echo", "cat -A",
    ] {
        t.send(&format!("slow | {filter}\r"), "\r\n");
        t.send("", "abba");
        let at = Instant::now();
        t.send("", "oddo");
        if at.elapsed() < Duration::from_millis(300) {
            late.push(filter);
        }
        t.send("", "$ ");
    }
    assert!(late.is_empty(), "these wait for the end of their input: {late:?}");
    t.send("exit\r", "\n");
    t.wait();
    drop(t);
    std::fs::remove_dir_all(&d).unwrap();
}
