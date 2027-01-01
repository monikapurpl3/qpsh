//! What people type after an hour in PowerShell or cmd: `cd C:\Users\me`,
//! `.\configure`, `$env:PATH`. Without quotes bash makes `C:Usersme` of the
//! first, which nobody can mean. So at the prompt (never in scripts) a path
//! whose folder exists is taken as one, and `$env:NAME` as `$NAME`.

use std::path::Path;

/// `src` as the shell should read it, if it has any of that. `heredocs`:
/// their texts stay as they are ([`crate::shell::parser::Parser::heredocs`]).
/// `var`: how a variable is spelled here, for PowerShell's `$env:Path`.
pub fn from_windows(src: &str, heredocs: &[(usize, usize)], cwd: &Path, var: impl Fn(&str) -> String) -> Option<String> {
    if !src.contains('\\') && !src.contains("$env:") {
        return None;
    }
    let c: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let (mut i, mut single, mut double, mut changed) = (0, false, false, false);
    while i < c.len() {
        if let Some(&(_, end)) = heredocs.iter().find(|(s, e)| (*s..*e).contains(&i)) {
            out.extend(&c[i..end]);
            i = end;
            continue;
        }
        let before = i.checked_sub(1).map(|p| c[p]);
        let starts = !single && !double && before.is_none_or(|b| b.is_whitespace() || ";|&()<>=".contains(b));
        if c[i] == '#' && starts && before != Some('=') {
            let end = c[i..].iter().position(|&x| x == '\n').map_or(c.len(), |n| i + n);
            out.extend(&c[i..end]);
            i = end;
            continue;
        }
        if starts {
            if let Some((path, end)) = path(&c, i).filter(|(p, _)| there(p, cwd)) {
                out.push_str(&path);
                (i, changed) = (end, true);
                continue;
            }
        }
        if !single && c[i..].starts_with(&['$', 'e', 'n', 'v', ':']) {
            let end = i + 5 + c[i + 5..].iter().take_while(|x| x.is_ascii_alphanumeric() || **x == '_').count();
            if c.get(i + 5).is_some_and(|x| x.is_ascii_alphabetic() || *x == '_') {
                let name = var(&c[i + 5..end].iter().collect::<String>());
                changed = true;
                // `$env:X = "y"`, `$env:PATH += ";C:\x"`
                let first = out.trim_end_matches([' ', '\t']).chars().next_back().is_none_or(|b| ";|&({\n".contains(b));
                let blank = |i: usize| i + c[i..].iter().take_while(|x| **x == ' ').count();
                let op = blank(end);
                let add = (c.get(op) == Some(&'+')) as usize;
                if first && !double && c.get(op + add) == Some(&'=') && c.get(op + add + 1) != Some(&'=') {
                    out.push_str(&format!("export {name}{}", if add == 1 { "+=" } else { "=" }));
                    i = blank(op + add + 1);
                    // (Its value is at the start of a word.)
                    if let Some((path, end)) = path(&c, i).filter(|(p, _)| there(p, cwd)) {
                        out.push_str(&path);
                        i = end;
                    }
                } else {
                    out.push_str(&format!("${{{name}}}"));
                    i = end;
                }
                continue;
            }
        }
        match c[i] {
            '\\' if !single && i + 1 < c.len() => {
                out.extend([c[i], c[i + 1]]);
                i += 2;
                continue;
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ => {}
        }
        out.push(c[i]);
        i += 1;
    }
    changed.then_some(out)
}

/// The word at `i`, if it starts like `C:\x`, `.\x` or `..\x`, with `/` for its
/// backslashes, and where it ends.
fn path(c: &[char], i: usize) -> Option<(String, usize)> {
    let root = match c[i..] {
        [d, ':', '\\', ..] if d.is_ascii_alphabetic() => 2,
        ['.', '\\', ..] => 1,
        ['.', '.', '\\', ..] => 2,
        _ => return None,
    };
    let after = c.get(i + root + 1);
    if !after.is_none_or(|n| n.is_alphanumeric() || n.is_whitespace() || "_.-~;".contains(*n)) {
        return None;
    }
    let (mut out, mut j) = (String::new(), i);
    while let Some(&x) = c.get(j) {
        match x {
            // (A blank in a name can be written like this.)
            '\\' if c.get(j + 1) == Some(&' ') && c.get(j + 2).is_some_and(|n| n.is_alphanumeric()) => {
                out.push_str("\\ ");
                j += 1;
            }
            '\\' => out.push('/'),
            _ if x.is_whitespace() || ";|&()<>'\"$`".contains(x) => break,
            _ => out.push(x),
        }
        j += 1;
    }
    Some((out, j))
}

/// Is it there, or at least the folder it is to be in?
fn there(path: &str, cwd: &Path) -> bool {
    let plain = path.replace("\\ ", " ");
    let plain = plain.split(['*', '?', '[', '{']).next().unwrap_or("");
    let p = qcore::resolve(cwd, plain);
    p.exists() || p.parent().is_some_and(|d| d.is_dir())
}

/// For a command that isn't there: what it is called here.
pub fn hint(name: &str) -> Option<String> {
    if let Some(var) = name.strip_prefix(':').filter(|v| crate::shell::parser::is_name(v)) {
        return Some(format!("`$env:{var}` is PowerShell's: here it is ${var}, and `export {var}=...` to set it"));
    }
    let (verb, noun) = name.split_once('-')?;
    let word = |w: &str| w.len() > 1 && w.starts_with(|c: char| c.is_ascii_uppercase()) && w.chars().all(|c| c.is_ascii_alphanumeric());
    if !word(verb) || !word(noun) {
        return None;
    }
    let here = match name.to_ascii_lowercase().as_str() {
        "get-childitem" => "ls",
        "set-location" => "cd",
        "get-location" => "pwd",
        "remove-item" => "rm",
        "copy-item" => "cp",
        "move-item" | "rename-item" => "mv",
        "new-item" => "mkdir or touch",
        "get-content" => "cat",
        "set-content" | "out-file" => "`> FILE`",
        "select-string" => "grep",
        "write-output" | "write-host" => "echo",
        "get-command" => "type",
        "get-process" => "ps",
        "stop-process" => "kill",
        "test-path" => "`[ -e PATH ]`",
        "invoke-webrequest" => "curl",
        _ => return Some(format!("{name} is a command of PowerShell: pwsh -c '{name} ...'")),
    };
    Some(format!("{name} is a command of PowerShell: here it is {here}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_words() {
        let d = std::env::temp_dir().join(format!("qpsh-typed-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub dir")).unwrap();
        std::fs::write(d.join("run.exe"), "").unwrap();
        let w = d.to_string_lossy().replace('/', "\\");
        let u = w.replace('\\', "/");
        let t = |s: &str| from_windows(s, &[], &d, |n| if n.eq_ignore_ascii_case("path") { "PATH".into() } else { n.into() }).unwrap_or("same".into());
        assert_eq!(t(&format!("cd {w}; ls {w}\\new {w}\\*.exe")), format!("cd {u}; ls {u}/new {u}/*.exe"));
        assert_eq!(t(&format!("cd {w}\\sub\\ dir && x={w}\\ && .\\run.exe ..\\")), format!("cd {u}/sub\\ dir && x={u}/ && ./run.exe ../"));
        assert_eq!(t("echo $env:Path \"$env:TEMP\\x\" '$env:no' \\$env:no"), "echo ${PATH} \"${TEMP}\\x\" '$env:no' \\$env:no");
        assert_eq!(t("$env:FOO = \"bar\"; $env:PATH += \";C:\\x\"; [ $env:A == b ]"), "export FOO=\"bar\"; export PATH+=\";C:\\x\"; [ ${A} == b ]");
        assert_eq!(t(&format!("$env:D = {w}")), format!("export D={u}"));
        // Everything else is bash's.
        for s in [r"sed s:\n:x: f", r"find . -name .\*", "a\\ b \\\\x", "'C:\\Windows' \"C:\\Windows\"", "# cd C:\\Windows", r"q:\no\such\place", "echo $environment ${env:-x}"] {
            assert_eq!(t(s), "same", "{s}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn hints() {
        assert_eq!(hint("Get-ChildItem").unwrap(), "Get-ChildItem is a command of PowerShell: here it is ls");
        assert!(hint("Get-Volume").unwrap().ends_with("pwsh -c 'Get-Volume ...'"));
        assert!(hint(":PATH").unwrap().contains("export PATH=..."));
        for n in ["apt-get", "x86_64-w64-mingw32-gcc", "Foo", "a:b", ":", "X-y"] {
            assert_eq!(hint(n), None, "{n}");
        }
    }
}
