//! Functions printed as bash prints them (`declare -f`, `type`): bash's
//! print_cmd.c, state for state. Commands one per line in a function
//! body, four spaces per level, `;` between commands, redirections as
//! `> file`, here-document bodies after the line that starts them.

use super::ast::*;

/// `name () \n{ \n    ...\n}`
pub fn function(name: &str, body: &Node) -> String {
    let mut p = Printer::default();
    if is_reserved(name) {
        p.out.push_str("function ");
    }
    p.out.push_str(name);
    p.out.push_str(" () \n");
    p.indent = 4;
    p.in_func = 1;
    p.out.push_str("{ \n");
    let (inner, redirs) = split_group(body);
    p.command(inner);
    p.flush_heredocs("");
    p.indent = 0;
    p.in_func = 0;
    if redirs.is_empty() {
        p.newline("}");
    } else {
        p.newline("} ");
        p.redir_list(redirs);
    }
    p.out
}

/// One command as text, the way $BASH_COMMAND shows it.
pub fn command_line(n: &Node) -> String {
    // The head of a loop or case (bash's DEBUG trap runs for it alone).
    let mut head = Printer::default();
    match n {
        Node::For { var, list, .. } => {
            head.for_head("for", var, list.as_deref());
            return head.out.trim_end().trim_end_matches(';').to_string();
        }
        Node::Select { var, list, .. } => {
            head.for_head("select", var, list.as_deref());
            return head.out.trim_end().trim_end_matches(';').to_string();
        }
        Node::Case { subject, .. } => return format!("case {} in ", word(subject)),
        _ => {}
    }
    job(n)
}

/// All of a command, as `jobs` and `fg` show it.
pub fn job(n: &Node) -> String {
    let mut p = Printer::default();
    p.skip = 1;
    p.command(n);
    p.out
}

/// A function's body without its outer braces, and the braces' redirections.
fn split_group(body: &Node) -> (&Node, &[Redir]) {
    match body {
        Node::Group { body, redirs } => (body, redirs),
        other => (other, &[]),
    }
}

fn is_reserved(w: &str) -> bool {
    matches!(w, "if" | "then" | "else" | "elif" | "fi" | "case" | "esac" | "for" | "select" | "while" | "until" | "do" | "done" | "in" | "function" | "time" | "{" | "}" | "!" | "[[" | "]]" | "coproc")
}

#[derive(Default)]
struct Printer {
    out: String,
    indent: usize,
    skip: u32,
    in_func: u32,
    /// Here-document bodies (body, delimiter) waiting for the end of the line.
    deferred: Vec<(String, String)>,
    was_heredoc: bool,
    connection: u32,
}

impl Printer {
    fn push(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn do_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push(' ');
        }
    }

    fn newline(&mut self, s: &str) {
        self.out.push('\n');
        self.do_indent();
        self.out.push_str(s);
    }

    /// `;` unless the line already ends with `&` or a newline.
    fn semicolon(&mut self) {
        if !(self.out.ends_with('&') || self.out.ends_with('\n')) {
            self.out.push(';');
        }
    }

    fn heredoc_bodies(&mut self, docs: Vec<(String, String)>) {
        self.out.push('\n');
        for (body, eof) in docs {
            self.out.push_str(&body);
            self.out.push_str(&eof);
            self.out.push('\n');
        }
        self.was_heredoc = true;
    }

    /// bash's print_deferred_heredocs: the connector text, then waiting
    /// here-document bodies.
    fn flush_heredocs(&mut self, connector: &str) {
        let show = !connector.is_empty() && (!connector.starts_with(';') || connector.len() > 1);
        if show {
            self.push(connector);
        }
        if !self.deferred.is_empty() {
            let docs = std::mem::take(&mut self.deferred);
            self.heredoc_bodies(docs);
            if show {
                self.out.push(' ');
            }
        }
    }

    fn command(&mut self, n: &Node) {
        if matches!(n, Node::Empty) || matches!(n, Node::List(items) if items.is_empty()) {
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
        } else {
            self.do_indent();
        }
        match n {
            Node::Bad { text, .. } => self.out.push_str(text.as_deref().unwrap_or_default()),
            Node::Empty => {}
            Node::Simple { assigns, words, redirs, .. } => {
                let mut parts: Vec<String> = assigns.iter().map(assign).collect();
                parts.extend(words.iter().map(word));
                self.push(&parts.join(" "));
                if !redirs.is_empty() {
                    self.out.push(' ');
                    self.redir_list(redirs);
                }
            }
            Node::Pipeline { cmds, bang, timed, stderr_pipe } => {
                if let Some(posix) = timed {
                    self.push(if *posix { "time -p " } else { "time " });
                }
                if *bang {
                    self.push("! ");
                }
                if cmds.len() > 1 {
                    self.connection += 1;
                }
                for (i, c) in cmds.iter().enumerate() {
                    // The pipeline's line is indented already.
                    self.skip += 1;
                    self.command(c);
                    if stderr_pipe.get(i).copied().unwrap_or(false) {
                        self.push(" 2>&1");
                    }
                    if i + 1 < cmds.len() {
                        self.flush_heredocs(" |");
                        self.out.push(' ');
                    }
                }
                if cmds.len() > 1 {
                    self.connection -= 1;
                }
            }
            Node::AndOr { first, rest } => {
                self.connection += 1;
                self.skip += 1;
                self.command(first);
                for (and, c) in rest {
                    self.flush_heredocs(if *and { " && " } else { " || " });
                    self.skip += 1;
                    self.command(c);
                }
                self.connection -= 1;
            }
            Node::List(items) => {
                if items.len() == 1 && !items[0].1 {
                    self.skip += 1;
                    self.command(&items[0].0);
                    return;
                }
                self.connection += 1;
                self.skip += 1;
                for (i, (c, bg)) in items.iter().enumerate() {
                    self.command(c);
                    let more = i + 1 < items.len();
                    if *bg {
                        self.flush_heredocs(" &");
                        if more {
                            self.out.push(' ');
                            self.skip += 1;
                        }
                    } else if more {
                        if self.deferred.is_empty() {
                            if !self.was_heredoc {
                                self.out.push(';');
                            } else {
                                self.was_heredoc = false;
                            }
                        } else {
                            self.flush_heredocs(if self.in_func > 0 { "" } else { ";" });
                        }
                        if self.in_func > 0 {
                            self.out.push('\n');
                        } else {
                            self.out.push(' ');
                            self.skip += 1;
                        }
                    }
                }
                self.connection -= 1;
            }
            Node::Subshell { body, redirs } => {
                self.push("( ");
                self.skip += 1;
                self.command(body);
                self.flush_heredocs("");
                self.push(" )");
                self.trailing_redirs(redirs);
            }
            Node::Group { body, redirs } => {
                self.push("{ ");
                if self.in_func == 0 {
                    self.skip += 1;
                } else {
                    self.out.push('\n');
                    self.indent += 4;
                }
                self.command(body);
                self.flush_heredocs("");
                if self.in_func > 0 {
                    self.out.push('\n');
                    self.indent -= 4;
                    self.do_indent();
                } else {
                    self.semicolon();
                    self.out.push(' ');
                }
                self.push("}");
                self.trailing_redirs(redirs);
            }
            Node::If { clauses, else_, redirs } => {
                self.if_chain(clauses, else_.as_deref());
                self.trailing_redirs(redirs);
            }
            Node::Loop { until, cond, body, redirs } => {
                self.push(if *until { "until " } else { "while " });
                self.skip += 1;
                self.command(cond);
                self.semicolon();
                self.push(" do\n");
                self.indent += 4;
                self.command(body);
                self.flush_heredocs("");
                self.indent -= 4;
                self.semicolon();
                self.newline("done");
                self.trailing_redirs(redirs);
            }
            Node::For { var, list, body, redirs, .. } => {
                self.for_head("for", var, list.as_deref());
                self.loop_body(body);
                self.trailing_redirs(redirs);
            }
            Node::Coproc { name, body } => {
                self.push("coproc ");
                if !matches!(**body, Node::Simple { .. }) {
                    self.push(&format!("{} ", word(name)));
                }
                self.skip += 1;
                self.command(body);
            }
            Node::Select { var, list, body, redirs } => {
                self.for_head("select", var, list.as_deref());
                self.loop_body(body);
                self.trailing_redirs(redirs);
            }
            Node::ArithFor { init, cond, step, body, redirs, .. } => {
                // (As bash: a missing one is 1, blanks at the end stay.)
                let text = |w: &Word| {
                    let t = w.raw.as_ref().map_or_else(|| word(w), |r| r.to_string());
                    let t = t.trim_start().to_string();
                    if t.is_empty() { "1".into() } else { t }
                };
                self.push(&format!("for (({}; {}; {}))", text(init), text(cond), text(step)));
                self.newline("do\n");
                self.indent += 4;
                self.command(body);
                self.flush_heredocs("");
                self.semicolon();
                self.indent -= 4;
                self.newline("done");
                self.trailing_redirs(redirs);
            }
            Node::Case { subject, arms, redirs, .. } => {
                self.push(&format!("case {} in ", word(subject)));
                self.indent += 4;
                for arm in arms {
                    self.newline("");
                    let pats: Vec<String> = arm.patterns.iter().map(word).collect();
                    self.push(&pats.join(" | "));
                    self.push(")\n");
                    self.indent += 4;
                    self.command(&arm.body);
                    self.indent -= 4;
                    self.flush_heredocs("");
                    self.newline(match arm.term {
                        CaseTerm::Break => ";;",
                        CaseTerm::FallThrough => ";&",
                        CaseTerm::Continue => ";;&",
                    });
                }
                self.indent -= 4;
                self.newline("esac");
                self.trailing_redirs(redirs);
            }
            Node::FuncDef { name, body, .. } => {
                self.push(&format!("function {name} () \n"));
                self.do_indent();
                self.push("{ \n");
                self.in_func += 1;
                self.indent += 4;
                let (inner, redirs) = split_group(body);
                self.command(inner);
                self.flush_heredocs("");
                self.indent -= 4;
                self.in_func -= 1;
                if redirs.is_empty() {
                    self.newline("}");
                } else {
                    self.newline("} ");
                    self.redir_list(redirs);
                }
            }
            Node::Arith { expr, redirs, .. } => {
                let t = expr.raw.as_ref().map_or_else(|| word(expr), |r| r.to_string());
                let inner = t.split_whitespace().collect::<Vec<_>>().join(" ");
                let blank = |b: bool| if b { " " } else { "" };
                self.push(&format!("(({}{inner}{}))", blank(t.starts_with(char::is_whitespace)), blank(t.ends_with(char::is_whitespace))));
                self.trailing_redirs(redirs);
            }
            Node::Cond { expr, redirs, .. } => {
                self.push("[[ ");
                let t = cond(expr, 0);
                self.push(&t);
                self.push(" ]]");
                self.trailing_redirs(redirs);
            }
        }
    }

    fn if_chain(&mut self, clauses: &[(Node, Node)], else_: Option<&Node>) {
        let Some(((test, then), rest)) = clauses.split_first() else { return };
        self.push("if ");
        self.skip += 1;
        self.command(test);
        self.semicolon();
        self.push(" then\n");
        self.indent += 4;
        self.command(then);
        self.indent -= 4;
        if !rest.is_empty() || else_.is_some() {
            self.semicolon();
            self.newline("else\n");
            self.indent += 4;
            if rest.is_empty() {
                if let Some(e) = else_ {
                    self.command(e);
                }
            } else {
                // elif: bash keeps it as an if inside the else.
                if self.skip > 0 {
                    self.skip -= 1;
                } else {
                    self.do_indent();
                }
                self.if_chain(rest, else_);
            }
            self.indent -= 4;
        }
        self.semicolon();
        self.newline("fi");
    }

    fn for_head(&mut self, kw: &str, var: &str, list: Option<&[Word]>) {
        let items = match list {
            Some(ws) => ws.iter().map(word).collect::<Vec<_>>().join(" "),
            None => "\"$@\"".to_string(),
        };
        self.push(&format!("{kw} {var} in {items};"));
    }

    fn loop_body(&mut self, body: &Node) {
        self.newline("do\n");
        self.indent += 4;
        self.command(body);
        self.flush_heredocs("");
        self.semicolon();
        self.indent -= 4;
        self.newline("done");
    }

    fn trailing_redirs(&mut self, redirs: &[Redir]) {
        if !redirs.is_empty() {
            self.out.push(' ');
            self.redir_list(redirs);
        }
    }

    fn redir_list(&mut self, redirs: &[Redir]) {
        let mut docs = Vec::new();
        for (i, r) in redirs.iter().enumerate() {
            if r.op == RedirOp::HereDoc {
                let raw = word(&r.target);
                let fd = r.fd.filter(|&f| f != 0).map(|f| f.to_string()).unwrap_or_default();
                self.push(&format!("{fd}<<{raw}"));
                let eof = r.target.unquoted_text();
                let body = r.heredoc.as_ref().and_then(|h| h.raw.as_ref().map(|r| r.to_string())).unwrap_or_default();
                docs.push((body, eof));
            } else {
                let s = redirection(r);
                self.push(&s);
            }
            if i + 1 < redirs.len() {
                self.out.push(' ');
            }
        }
        if !docs.is_empty() {
            if self.connection > 0 {
                self.deferred.extend(docs);
            } else {
                self.heredoc_bodies(docs);
            }
        }
    }
}

/// One redirection as bash prints it.
fn redirection(r: &Redir) -> String {
    let t = word(&r.target);
    let var = r.fd_var.as_ref().map(|v| format!("{{{v}}}"));
    let num = |def: u32| -> String {
        match (&var, r.fd) {
            (Some(v), _) => v.clone(),
            (None, Some(f)) if f != def => f.to_string(),
            _ => String::new(),
        }
    };
    let digits = !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    match r.op {
        RedirOp::In => format!("{}< {t}", num(0)),
        RedirOp::Out => format!("{}> {t}", num(1)),
        RedirOp::Clobber => format!("{}>| {t}", num(1)),
        RedirOp::Append => format!("{}>> {t}", num(1)),
        // bash compares with 1 here, so the default fd 0 shows.
        RedirOp::InOut => match (&var, r.fd.unwrap_or(0)) {
            (Some(v), _) => format!("{v}<> {t}"),
            (None, 1) => format!("<> {t}"),
            (None, f) => format!("{f}<> {t}"),
        },
        RedirOp::DupIn | RedirOp::DupOut => {
            let out = r.op == RedirOp::DupOut;
            let (ch, def) = if out { ('>', 1) } else { ('<', 0) };
            let fd = r.fd.unwrap_or(def);
            let lhs = var.clone().unwrap_or_else(|| fd.to_string());
            if t == "-" {
                return format!("{lhs}>&-");
            }
            if digits || (t.ends_with('-') && t[..t.len() - 1].bytes().all(|b| b.is_ascii_digit()) && t.len() > 1) {
                return format!("{lhs}{ch}&{t}");
            }
            if var.is_some() {
                return format!("{lhs}{ch}&{t}");
            }
            if out && fd == 1 {
                // >&file is &>file unless it could be a number.
                let c = t.chars().next().unwrap_or(' ');
                if c != '-' && !c.is_ascii_digit() && c != '$' && c != '`' {
                    return format!("&> {t}");
                }
                return format!(">&{t}");
            }
            if !out && fd == 0 {
                return format!("<&{t}");
            }
            format!("{fd}{ch}&{t}")
        }
        RedirOp::HereStr => format!("{}<<< {t}", num(0)),
        RedirOp::OutErr => format!("&> {t}"),
        RedirOp::AppendErr => format!("&>> {t}"),
        RedirOp::HereDoc => format!("<<{t}"),
    }
}

pub fn assign(a: &Assign) -> String {
    if let Some(r) = &a.raw {
        return normalize_ansi(r);
    }
    let op = if a.append { "+=" } else { "=" };
    let idx = a.index.as_ref().map(|i| format!("[{}]", word(i))).unwrap_or_default();
    match &a.value {
        AssignValue::Scalar(w) => format!("{}{idx}{op}{}", a.name, word(w)),
        AssignValue::Array(elems) => format!("{}{idx}{op}({})", a.name, elems.iter().map(elem).collect::<Vec<_>>().join(" ")),
    }
}

fn elem(e: &ArrayElem) -> String {
    match &e.key {
        Some(k) => format!("[{}]{}{}", word(k), if e.append { "+=" } else { "=" }, word(&e.value)),
        None => word(&e.value),
    }
}

pub fn arith_text(w: &Word) -> String {
    match &w.raw {
        Some(r) => r.trim().to_string(),
        None => word(w).trim().to_string(),
    }
}

/// `[[ ]]` contents; `prec` 0 = or, 1 = and, 2 = operand.
fn cond(e: &CondExpr, prec: u8) -> String {
    match e {
        CondExpr::Word(w) => word(w),
        CondExpr::Unary(op, w) => format!("{op} {}", word(w)),
        CondExpr::Binary(op, a, b) => format!("{} {op} {}", word(a), word(b)),
        CondExpr::Not(x) => format!("! {}", cond(x, 2)),
        CondExpr::Group(x) => format!("( {} )", cond(x, 0)),
        CondExpr::And(a, b) => {
            let s = format!("{} && {}", cond(a, 1), cond(b, 1));
            if prec > 1 { format!("( {s} )") } else { s }
        }
        CondExpr::Or(a, b) => {
            let s = format!("{} || {}", cond(a, 0), cond(b, 0));
            if prec > 0 { format!("( {s} )") } else { s }
        }
    }
}

/// A word as written (with `$'...'` turned into its single-quoted value,
/// as bash stores it), or rebuilt from its parts.
pub fn word(w: &Word) -> String {
    if let Some(r) = &w.raw {
        return normalize_ansi(&comsubs(r, &w.parts));
    }
    let mut s = String::new();
    parts(&w.parts, &mut s, false);
    s
}

/// The `$(...)` of a word's text as bash prints them: parsed and written anew. Those of
/// several lines stay as they are written.
fn comsubs(raw: &str, parts: &[WordPart]) -> String {
    fn all<'a>(parts: &'a [WordPart], out: &mut Vec<&'a Node>) {
        for p in parts {
            match p {
                WordPart::CmdSub(n) => out.push(n),
                WordPart::DQuoted(p) => all(p, out),
                _ => {}
            }
        }
    }
    let mut nodes = Vec::new();
    all(parts, &mut nodes);
    // (Backquotes give the same nodes and keep their text: then it can't be told which is which.)
    if nodes.is_empty() || raw.contains(['`', '\n']) {
        return raw.to_string();
    }
    let c: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let (mut i, mut k, mut quoted) = (0, 0, false);
    while i < c.len() {
        match c[i] {
            '\\' => {
                out.extend(&c[i..(i + 2).min(c.len())]);
                i += 2;
            }
            '\'' if !quoted => {
                let end = c[i + 1..].iter().position(|x| *x == '\'').map_or(c.len(), |p| i + p + 2);
                out.extend(&c[i..end]);
                i = end;
            }
            '$' if c.get(i + 1) == Some(&'(') => {
                let Some(end) = super::history::close(&c, i + 1) else { return raw.to_string() };
                let text: String = c[i + 2..end - 1].iter().collect();
                if text.starts_with('(') && text.ends_with(')') {
                    out.extend(&c[i..end]);
                } else if text.trim_start().starts_with('<') {
                    k += 1;
                    out.extend(&c[i..end]);
                } else {
                    let Some(n) = nodes.get(k) else { return raw.to_string() };
                    k += 1;
                    let new = job(n);
                    // (`$((` would be arithmetic.)
                    out.push_str(&format!("$({}{new})", if new.starts_with('(') { " " } else { "" }));
                }
                i = end;
            }
            x => {
                quoted ^= x == '"';
                out.push(x);
                i += 1;
            }
        }
    }
    if k == nodes.len() { out } else { raw.to_string() }
}

fn parts(ps: &[WordPart], s: &mut String, in_dq: bool) {
    for (i, p) in ps.iter().enumerate() {
        // $name, unless a name character follows (then ${name}).
        let next_is_name = match ps.get(i + 1) {
            Some(WordPart::Lit(t)) | Some(WordPart::Quoted(t)) => t.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'),
            _ => false,
        };
        match p {
            WordPart::Lit(t) => s.push_str(t),
            WordPart::Quoted(t) => {
                if in_dq {
                    for (i, c) in t.char_indices() {
                        // (A backslash before other characters is itself.)
                        if matches!(c, '$' | '`' | '"') || (c == '\\' && t[i + 1..].starts_with(['$', '`', '"', '\\'])) {
                            s.push('\\');
                        }
                        s.push(c);
                    }
                } else if t == "'" {
                    s.push_str("\\'");
                } else {
                    s.push('\'');
                    s.push_str(&t.replace('\'', "'\\''"));
                    s.push('\'');
                }
            }
            WordPart::DQuoted(inner) => {
                s.push('"');
                parts(inner, s, true);
                s.push('"');
            }
            WordPart::Param(pe) if pe.index.is_none() && !pe.indirect && matches!(pe.op, ParamOp::Plain) && !next_is_name => {
                s.push('$');
                s.push_str(&pe.name);
            }
            WordPart::Param(pe) => {
                s.push_str(if matches!(pe.op, ParamOp::Length) { "${#" } else { "${" });
                if pe.indirect {
                    s.push('!');
                }
                s.push_str(&pe.name);
                if let Some(i) = &pe.index {
                    s.push('[');
                    s.push_str(&word(i));
                    s.push(']');
                }
                operator(&pe.op, s, in_dq);
                s.push('}');
            }
            WordPart::CmdSub(n) => {
                let t = command_line(n);
                s.push_str("$(");
                s.push_str(if t.contains('\n') { "..." } else { &t });
                s.push(')');
            }
            WordPart::Bare(n) => s.push_str(&format!("${n}")),
            WordPart::Value(w) => s.push_str(&word(w)),
            WordPart::ArithIndex(_, w) => {
                s.push('[');
                s.push_str(&arith_text(w));
                s.push(']');
            }
            WordPart::Arith(w) => {
                s.push_str("$((");
                s.push_str(&arith_text(w));
                s.push_str("))");
            }
            WordPart::Tilde(u) => {
                s.push('~');
                s.push_str(u);
            }
            WordPart::ProcSub(_, out) => s.push_str(if *out { ">(...)" } else { "<(...)" }),
            WordPart::ArrayLit(elems) => {
                s.push('(');
                s.push_str(&elems.iter().map(elem).collect::<Vec<_>>().join(" "));
                s.push(')');
            }
            WordPart::BadSubst(t) => s.push_str(t),
        }
    }
}

/// What comes after the name in `${name...}`.
fn operator(op: &ParamOp, s: &mut String, in_dq: bool) {
    let mut put = |sign: String, w: &Word| {
        s.push_str(&sign);
        parts(&w.parts, s, in_dq);
    };
    let colon = |on: &bool, sign: char| if *on { format!(":{sign}") } else { sign.to_string() };
    let twice = |on: &bool, sign: char| if *on { format!("{sign}{sign}") } else { sign.to_string() };
    match op {
        ParamOp::Plain | ParamOp::Length => {}
        ParamOp::Default(c, w) => put(colon(c, '-'), w),
        ParamOp::Assign(c, w) => put(colon(c, '='), w),
        ParamOp::Error(c, w) => put(colon(c, '?'), w),
        ParamOp::Alt(c, w) => put(colon(c, '+'), w),
        ParamOp::TrimPrefix(long, w) => put(twice(long, '#'), w),
        ParamOp::TrimSuffix(long, w) => put(twice(long, '%'), w),
        ParamOp::Replace(all, anchor, pat, rep) => {
            put(if *all { "//" } else { ["/", "/#", "/%"][(*anchor as usize).min(2)] }.into(), pat);
            if let Some(r) = rep {
                put("/".into(), r);
            }
        }
        ParamOp::Substr(at, len) => {
            put(":".into(), at);
            if let Some(l) = len {
                put(":".into(), l);
            }
        }
        ParamOp::Case(c, all, w) => put(twice(all, *c), w),
        ParamOp::Transform(c) => s.push_str(&format!("@{c}")),
    }
}

/// `$'...'` in source text becomes `'value'`, as bash's parser leaves it.
fn normalize_ansi(raw: &str) -> String {
    if !raw.contains("$'") {
        return raw.to_string();
    }
    let c: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let (mut i, mut dq) = (0, false);
    while i < c.len() {
        match c[i] {
            '\\' => {
                out.push(c[i]);
                if let Some(&n) = c.get(i + 1) {
                    out.push(n);
                }
                i += 2;
            }
            '"' => {
                dq = !dq;
                out.push('"');
                i += 1;
            }
            '\'' if !dq => {
                let end = c[i + 1..].iter().position(|&x| x == '\'').map(|p| i + 1 + p).unwrap_or(c.len() - 1);
                out.extend(&c[i..=end]);
                i = end + 1;
            }
            '$' if !dq && c.get(i + 1) == Some(&'\'') => {
                let mut j = i + 2;
                while j < c.len() && c[j] != '\'' {
                    j += if c[j] == '\\' { 2 } else { 1 };
                }
                let inner: String = c[i + 2..j.min(c.len())].iter().collect();
                let v = super::parser::decode_ansi_c(&inner);
                if v == "'" {
                    out.push_str("\\'");
                    i = j + 1;
                    continue;
                }
                out.push('\'');
                out.push_str(&v.replace('\'', "'\\''"));
                out.push('\'');
                i = j + 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}
