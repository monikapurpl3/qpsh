//! What an interactive shell tells the terminal with OSC sequences: the
//! window title (OSC 2), the current folder (OSC 7, and 9;9 for Windows
//! Terminal and ConEmu), and where prompts, commands and their output
//! start (OSC 133, "shell integration").
//!
//! `QPSH_OSC=0` turns it off; `QPSH_TITLE` is the title, written like PS1.

use crate::interactive::expand_prompt;
use crate::shell::exec::Shell;
use qcore::term::{file_url, plain, ST};

#[derive(Default)]
pub struct Osc {
    /// The console doesn't understand sequences.
    off: bool,
    /// There has been a prompt.
    prompted: bool,
    /// A command has run since the last prompt.
    ran: bool,
    /// The user's own prompt has marks: these stay out of the way.
    own_marks: bool,
    title: String,
}

impl Osc {
    /// `vt`: whether the console understands sequences.
    pub fn new(vt: bool) -> Osc {
        Osc { off: !vt, ..Osc::default() }
    }

    fn enabled(&self, sh: &Shell) -> bool {
        !self.off && sh.get("QPSH_OSC").as_deref() != Some("0") && sh.get("TERM").as_deref() != Some("dumb")
    }

    /// Whether a title was set that has to be taken back at the end.
    pub fn titled(&self) -> bool {
        !self.title.is_empty()
    }

    /// Before PROMPT_COMMAND and PS1, whose own title then wins.
    pub fn before_prompt(&mut self, sh: &mut Shell) -> String {
        let mut out = String::new();
        if !self.enabled(sh) {
            return out;
        }
        if self.own_marks {
        } else if self.ran {
            out.push_str(&format!("\x1b]133;D;{}{ST}", sh.status));
        } else if self.prompted {
            // Nothing was run: an empty line, or Ctrl-C.
            out.push_str(&format!("\x1b]133;D{ST}"));
        }
        self.ran = false;
        self.prompted = true;
        let template = sh.get("QPSH_TITLE").unwrap_or_else(|| "\\w".into());
        self.title = if matches!(template.as_str(), "" | "0") { String::new() } else { plain(&expand_prompt(sh, &template)) };
        if !self.title.is_empty() {
            out.push_str(&format!("\x1b]2;{}{ST}", self.title));
        }
        let cwd = plain(&qcore::display_path(&sh.cwd));
        out.push_str(&format!("\x1b]9;9;\"{}\"{ST}\x1b]7;{}{ST}", cwd.replace('/', "\\"), file_url(&cwd)));
        out
    }

    /// The prompt with the marks for where it and the command start.
    pub fn prompt(&mut self, sh: &Shell, prompt: String) -> String {
        self.own_marks = prompt.contains("\x1b]133;") || prompt.contains("\x1b]633;");
        if !self.enabled(sh) || self.own_marks {
            return prompt;
        }
        format!("\x1b]133;A{ST}{prompt}\x1b]133;B{ST}")
    }

    /// Before the output of `cmd`.
    pub fn before_command(&mut self, sh: &Shell, cmd: &str) -> String {
        self.ran = true;
        if !self.enabled(sh) {
            return String::new();
        }
        let mut out = if self.own_marks { String::new() } else { format!("\x1b]133;C{ST}") };
        if !self.title.is_empty() {
            let line = plain(cmd.trim().lines().next().unwrap_or(""));
            let mut short: String = line.chars().take(60).collect();
            if short.len() < line.len() {
                short.push('…');
            }
            out.push_str(&format!("\x1b]2;{short} - {}{ST}", self.title));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences() {
        let mut sh = Shell::new();
        sh.cwd = "C:/Windows/System32".into();
        let _ = sh.set("HOME", "C:/none");
        let _ = sh.set("TERM", "xterm-256color");
        let mut o = Osc::new(true);
        let show = |s: String| s.replace(ST, "<ST>").replace("\x1b]", "<").replace('\x07', "<BEL>");
        let place = "<9;9;\"C:\\Windows\\System32\"<ST><7;file:///C:/Windows/System32<ST>";
        assert_eq!(show(o.before_prompt(&mut sh)), format!("<2;C:/Windows/System32<ST>{place}"));
        assert_eq!(show(o.prompt(&sh, "$ ".into())), "<133;A<ST>$ <133;B<ST>");
        assert_eq!(show(o.before_command(&sh, "make \x1b]52;c;eA==\x07 -j\nsecond")), "<133;C<ST><2;make ]52;c;eA== -j - C:/Windows/System32<ST>");
        sh.status = 3;
        let _ = sh.set("QPSH_TITLE", "my \\W");
        assert_eq!(show(o.before_prompt(&mut sh)), format!("<133;D;3<ST><2;my System32<ST>{place}"));
        // A prompt with marks of its own.
        assert_eq!(show(o.prompt(&sh, "\x1b]133;A\x07$ ".into())), "<133;A<BEL>$ ");
        let _ = sh.set("QPSH_TITLE", "");
        assert_eq!(show(o.before_prompt(&mut sh)), place);
        assert!(!o.titled());
        assert_eq!(o.before_command(&sh, "ls"), "");
        assert_eq!(show(o.before_prompt(&mut sh)), place);
        o.prompt(&sh, "$ ".into());
        assert_eq!(show(o.before_prompt(&mut sh)), format!("<133;D<ST>{place}"));
        let _ = sh.set("QPSH_OSC", "0");
        assert_eq!(o.prompt(&sh, "$ ".into()) + &o.before_prompt(&mut sh) + &o.before_command(&sh, "ls"), "$ ");
    }
}
