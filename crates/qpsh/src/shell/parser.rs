//! Recursive-descent parser for POSIX sh plus the common bash extensions.
//!
//! Works directly on characters (no separate token stream), parsing words
//! into structured parts as it goes. Command substitutions are parsed at
//! parse time, so loops never re-parse. CRLF input is normalised to LF.

use super::ast::*;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ParseError {
    pub msg: String,
    pub line: u32,
    /// True if more input could complete the construct (interactive PS2).
    pub incomplete: bool,
    /// bash discards just this command and goes on (an error inside an
    /// array assignment's parentheses); other syntax errors end a script.
    pub recover: bool,
}

/// Some code has $BASH_COMMAND in it.
pub static COMMAND_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// ${x@Q} and the others.
pub const TRANSFORMS: &str = "UuLQEPAaKk";

type PResult<T> = Result<T, ParseError>;

const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "fi", "do", "done", "case", "esac", "while", "until", "for", "in", "function",
    "select", "time", "{", "}", "!", "[[", "]]", "coproc",
];

/// Words that end a compound list.
const LIST_TERMS: &[&str] = &["then", "else", "elif", "fi", "do", "done", "esac", "}"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Normal word: stops at blanks and metacharacters.
    Normal,
    /// Inside ${...} operator words / [[ =~ ]] etc.: blanks are literal.
    Embedded,
    /// Heredoc body / arithmetic: quotes are literal, only $ ` \ special.
    Heredoc,
    /// Arithmetic: quotes are removed, metachars literal.
    Arith,
}

pub fn is_name(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if c == '_' || c.is_ascii_alphabetic()) && it.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn is_name_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic()
}

fn is_name_char(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

fn is_meta(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>')
}

pub struct Parser {
    src: Vec<char>,
    pos: usize,
    /// Inside "..." (the word of ${v-word} follows double-quote rules).
    dq_depth: u32,
    /// In a here-document, where `$'...'` is text, but for `${x#...}` and its like.
    here: bool,
    /// Inside a function definition: words keep their source text.
    raw_words: u32,
    /// Blanks and operators up to here are part of the word (an assignment's
    /// subscript: a[i + 1]=, a[(x&3)*2]=).
    subscript_blanks: Option<usize>,
    /// set -o posix, as the shell has it when this command is read.
    pub posix: bool,
    pub line: u32,
    aliases: Option<Arc<HashMap<String, String>>>,
    /// (alias name, end position of its expansion) — prevents recursion.
    alias_guard: Vec<(String, usize)>,
    /// Where the text of an alias ends: its newlines are no lines of the script.
    alias_end: usize,
    /// An alias ending in a blank: the next word (starting at or after
    /// this position, the end of its expansion) is checked for aliases too.
    alias_next: Option<usize>,
    /// Index of the newline after which pending heredoc bodies start.
    heredoc_nl: Option<usize>,
    /// Where parsing resumes after that newline (end of the last body).
    heredoc_resume: Option<usize>,
    /// Where the texts of heredocs are, each with its last line.
    pub heredocs: Vec<(usize, usize)>,
    /// Command substitutions around this place.
    comsubs: u32,
    /// (line, text), for the shell to show.
    pub warnings: Vec<(u32, String)>,
    /// Interactive: unterminated heredocs are "incomplete" errors.
    pub interactive: bool,
    depth: u32,
}

impl Parser {
    pub fn new(src: &str, line: u32) -> Parser {
        let src: Vec<char> = if src.contains('\r') {
            src.replace("\r\n", "\n").chars().collect()
        } else {
            src.chars().collect()
        };
        Parser {
            src,
            pos: 0,
            comsubs: 0,
            warnings: Vec::new(),
            dq_depth: 0,
            here: false,
            raw_words: 0,
            subscript_blanks: None,
            posix: false,
            line,
            aliases: None,
            alias_guard: Vec::new(),
            alias_end: 0,
            alias_next: None,
            heredoc_nl: None,
            heredoc_resume: None,
            heredocs: Vec::new(),
            interactive: false,
            depth: 0,
        }
    }


    pub fn set_aliases(&mut self, a: Option<Arc<HashMap<String, String>>>) {
        self.aliases = a.filter(|m| !m.is_empty());
    }

    // ------------------------------------------------------------ chars

    #[inline]
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, n: usize) -> Option<char> {
        self.src.get(self.pos + n).copied()
    }

    #[inline]
    pub fn at_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn bump(&mut self) -> Option<char> {
        let c = *self.src.get(self.pos)?;
        if c == '\n' {
            self.line += (self.pos >= self.alias_end) as u32;
            if self.heredoc_nl == Some(self.pos) {
                self.heredoc_nl = None;
                if let Some(r) = self.heredoc_resume.take() {
                    let skipped = self.src[self.pos + 1..r.min(self.src.len())].iter().filter(|&&c| c == '\n').count();
                    self.line += skipped as u32;
                    self.pos = r;
                    return Some(c);
                }
            }
        }
        self.pos += 1;
        Some(c)
    }

    fn starts_with(&self, s: &str) -> bool {
        let mut i = self.pos;
        for c in s.chars() {
            if self.src.get(i) != Some(&c) {
                return false;
            }
            i += 1;
        }
        true
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.starts_with(s) {
            for _ in s.chars() {
                self.bump();
            }
            true
        } else {
            false
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(ParseError { msg: msg.into(), line: self.line, incomplete: false, recover: false })
    }

    fn eof_err<T>(&self, what: &str) -> PResult<T> {
        // (After the last line, whether or not a newline ends that.)
        let line = self.line + (self.src.last() != Some(&'\n')) as u32;
        Err(ParseError { msg: format!("syntax error: unexpected end of file{what}"), line, incomplete: true, recover: false })
    }

    /// The input ends inside quotes or an expansion that began at `line`.
    fn eof_quote<T>(&self, end: char, line: u32) -> PResult<T> {
        Err(ParseError { msg: format!("unexpected EOF while looking for matching `{end}'"), line, incomplete: true, recover: false })
    }

    fn unexpected<T>(&self) -> PResult<T> {
        if self.at_eof() {
            return self.eof_err("");
        }
        let tok = self.token_text();
        self.err(format!("syntax error near unexpected token `{tok}'"))
    }

    fn token_text(&self) -> String {
        match self.peek() {
            None => "end of file".into(),
            Some('\n') => "newline".into(),
            Some(c) if is_meta(c) => {
                for op in [";;&", ";;", ";&", "&&", "||", "|&", "&>>", "<<<", "<<-", ">>", "<<", "&>", ">&", "<&", "<>", ">|"] {
                    if self.starts_with(op) {
                        return op.into();
                    }
                }
                c.to_string()
            }
            _ => {
                let mut s = String::new();
                let mut i = self.pos;
                while let Some(&c) = self.src.get(i) {
                    if is_meta(c) {
                        break;
                    }
                    s.push(c);
                    i += 1;
                }
                s
            }
        }
    }

    /// Skip blanks, line continuations and comments (not newlines).
    /// A line that goes on: the backslash and the newline are not there.
    fn skip_joins(&mut self) {
        while self.peek() == Some('\\') && self.peek_at(1) == Some('\n') {
            self.bump();
            self.bump();
        }
    }

    fn skip_blanks(&mut self) {
        loop {
            match self.peek() {
                Some(' ') | Some('\t') => {
                    self.bump();
                }
                Some('\\') if self.peek_at(1) == Some('\n') => {
                    self.bump();
                    self.bump();
                }
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                _ => break,
            }
        }
    }

    /// Skip blanks, comments and newlines.
    fn skip_ws_nl(&mut self) {
        loop {
            self.skip_blanks();
            if self.peek() == Some('\n') {
                self.bump();
            } else {
                break;
            }
        }
    }

    /// If a reserved word starts here (and is delimited), return it.
    fn peek_reserved(&self) -> Option<&'static str> {
        self.reserved_here().map(|(w, _)| w)
    }

    /// The same, with its length in the text: a line can go on in the middle of a word or
    /// right after it (`do\`).
    fn reserved_here(&self) -> Option<(&'static str, usize)> {
        let mut i = self.pos;
        let mut s = String::new();
        while let Some(&c) = self.src.get(i) {
            if is_meta(c) {
                break;
            }
            if c == '\\' && self.src.get(i + 1) == Some(&'\n') {
                i += 2;
                continue;
            }
            if !(c.is_ascii_alphabetic() || matches!(c, '{' | '}' | '!' | '[' | ']')) {
                return None;
            }
            s.push(c);
            i += 1;
            if s.len() > 8 {
                return None;
            }
        }
        RESERVED.iter().copied().find(|r| *r == s).map(|w| (w, i - self.pos))
    }

    fn eat_reserved(&mut self, w: &str) -> bool {
        match self.reserved_here() {
            Some((r, n)) if r == w => {
                for _ in 0..n {
                    self.bump();
                }
                true
            }
            _ => false,
        }
    }

    fn expect_reserved(&mut self, w: &str) -> PResult<()> {
        self.skip_ws_nl();
        self.closing_alias();
        if self.eat_reserved(w) {
            Ok(())
        } else if self.at_eof() {
            self.eof_err(&format!(" (expected `{w}')"))
        } else {
            self.unexpected()
        }
    }

    // ------------------------------------------------------------ top level

    /// Parse everything into one List node.
    pub fn parse_program(&mut self) -> PResult<Node> {
        let mut items: Vec<(Node, bool)> = Vec::new();
        while let Some(n) = self.parse_next()? {
            if let Node::List(v) = n {
                items.extend(v);
            } else {
                items.push((n, false));
            }
        }
        Ok(Node::List(items))
    }

    /// Parse the next complete command (one logical line). None at EOF.
    pub fn parse_next(&mut self) -> PResult<Option<Node>> {
        self.skip_ws_nl();
        if self.at_eof() {
            return Ok(None);
        }
        let mut items = Vec::new();
        loop {
            self.skip_blanks();
            if self.at_eof() || self.peek() == Some('\n') {
                break;
            }
            let n = self.parse_and_or()?;
            self.skip_blanks();
            match self.peek() {
                Some('&') if !self.starts_with("&&") && !self.starts_with("&>") => {
                    self.bump();
                    items.push((n, true));
                }
                Some(';') if !self.starts_with(";;") && !self.starts_with(";&") => {
                    self.bump();
                    items.push((n, false));
                }
                None | Some('\n') => {
                    items.push((n, false));
                    break;
                }
                _ => return self.unexpected(),
            }
        }
        if self.peek() == Some('\n') {
            self.bump();
        }
        Ok(Some(if items.len() == 1 && !items[0].1 { items.pop().unwrap().0 } else { Node::List(items) }))
    }

    fn at_list_end(&self) -> bool {
        match self.peek() {
            None | Some(')') => true,
            Some(';') => self.starts_with(";;") || self.starts_with(";&"),
            _ => matches!(self.peek_reserved(), Some(w) if LIST_TERMS.contains(&w)),
        }
    }

    fn parse_compound_list(&mut self, allow_empty: bool) -> PResult<Node> {
        self.depth += 1;
        if self.depth > 500 {
            return self.err("syntax error: nesting too deep");
        }
        let mut items: Vec<(Node, bool)> = Vec::new();
        loop {
            self.skip_ws_nl();
            self.closing_alias();
            if self.at_list_end() {
                break;
            }
            let n = self.parse_and_or()?;
            self.skip_blanks();
            match self.peek() {
                Some('&') if !self.starts_with("&&") && !self.starts_with("&>") => {
                    self.bump();
                    items.push((n, true));
                }
                Some(';') if !self.starts_with(";;") && !self.starts_with(";&") => {
                    self.bump();
                    items.push((n, false));
                }
                Some('\n') => {
                    self.bump();
                    items.push((n, false));
                }
                _ => {
                    items.push((n, false));
                    if !self.at_list_end() {
                        return self.unexpected();
                    }
                }
            }
        }
        self.depth -= 1;
        if items.is_empty() && !allow_empty {
            return self.unexpected();
        }
        Ok(if items.len() == 1 && !items[0].1 { items.pop().unwrap().0 } else { Node::List(items) })
    }

    /// An alias for a word that ends the list: `alias DONE='}'`.
    fn closing_alias(&mut self) {
        let Some(aliases) = &self.aliases else { return };
        let name: String = self.src[self.pos.min(self.src.len())..].iter().take_while(|c| !is_meta(**c)).collect();
        let closes = |v: &String| matches!(v.split_whitespace().next(), Some("}" | "do" | "done" | "then" | "else" | "elif" | "fi" | "esac" | ")"));
        if aliases.get(&name).is_some_and(closes) {
            self.try_alias();
        }
    }

    fn parse_and_or(&mut self) -> PResult<Node> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            self.skip_blanks();
            let is_and = if self.starts_with("&&") {
                true
            } else if self.starts_with("||") {
                false
            } else {
                break;
            };
            self.bump();
            self.bump();
            self.skip_ws_nl();
            if self.at_eof() {
                return self.eof_err("");
            }
            rest.push((is_and, self.parse_pipeline()?));
        }
        if rest.is_empty() { Ok(first) } else { Ok(Node::AndOr { first: Box::new(first), rest }) }
    }

    fn parse_pipeline(&mut self) -> PResult<Node> {
        self.skip_blanks();
        let (mut timed, mut bang, mut any_bang) = (None, false, false);
        // In any order and as often as anybody likes: `! time time -p -- ! x`.
        loop {
            if self.eat_reserved("time") {
                self.skip_blanks();
                let mut option = |o: &str| {
                    let there = self.starts_with(o) && self.peek_at(2).is_none_or(is_meta);
                    if there {
                        self.bump();
                        self.bump();
                        self.skip_blanks();
                    }
                    there
                };
                // (`time --` is the POSIX format as well, like `time -p`.)
                let (p, end) = (option("-p"), option("--"));
                timed = Some(p || end || timed == Some(true));
            } else if self.eat_reserved("!") {
                bang = !bang;
                any_bang = true;
                self.skip_blanks();
            } else {
                break;
            }
        }
        if (timed.is_some() || any_bang) && !self.starts_with("&&") && (self.at_eof() || matches!(self.peek(), Some('\n') | Some(';') | Some('&'))) {
            // `time` alone or `!` alone
            return Ok(Node::Pipeline { cmds: vec![Node::Empty], bang, timed, stderr_pipe: vec![false] });
        }
        let mut cmds = vec![self.parse_command()?];
        let mut stderr_pipe = Vec::new();
        loop {
            self.skip_blanks();
            if self.peek() == Some('|') && self.peek_at(1) != Some('|') {
                self.bump();
                let both = if self.peek() == Some('&') {
                    self.bump();
                    true
                } else {
                    false
                };
                stderr_pipe.push(both);
                self.skip_ws_nl();
                if self.at_eof() {
                    return self.eof_err("");
                }
                cmds.push(self.parse_command()?);
            } else {
                break;
            }
        }
        stderr_pipe.push(false);
        if cmds.len() == 1 && !bang && timed.is_none() {
            Ok(cmds.pop().unwrap())
        } else {
            Ok(Node::Pipeline { cmds, bang, timed, stderr_pipe })
        }
    }

    fn parse_command(&mut self) -> PResult<Node> {
        self.skip_blanks();
        let mut node = match self.peek_reserved() {
            Some("if") => self.parse_if()?,
            Some("while") => self.parse_loop(false)?,
            Some("until") => self.parse_loop(true)?,
            Some("for") => self.parse_for()?,
            Some("select") => self.parse_select()?,
            Some("case") => self.parse_case()?,
            Some("{") => {
                self.eat_reserved("{");
                let body = self.parse_compound_list(false)?;
                self.expect_reserved("}")?;
                Node::Group { body: Box::new(body), redirs: Vec::new() }
            }
            Some("function") => return self.parse_function_kw(),
            Some("coproc") => return self.parse_coproc(),
            Some("[[") => self.parse_cond()?,
            // (`time` is a keyword where a pipeline starts; here, after a `|`, a command.)
            Some(w) if w != "time" => return self.unexpected(),
            _ => {
                if self.peek() == Some('(') {
                    if self.peek_at(1) == Some('(') {
                        if let Some(end) = self.find_arith_end(self.pos + 2) {
                            let line = self.line;
                            let text: String = self.src[self.pos + 2..end].iter().collect();
                            while self.pos < end + 2 {
                                self.bump();
                            }
                            let mut expr = Parser::parse_arith_word(&text, line)?;
                            if self.raw_words > 0 {
                                expr.raw = Some(Arc::new(text));
                            }
                            let mut n = Node::Arith { expr, redirs: Vec::new(), line };
                            self.parse_trailing_redirs(&mut n)?;
                            return Ok(n);
                        }
                    }
                    let arith = (self.peek_at(1) == Some('(')).then_some(self.line);
                    self.bump();
                    let body = match (self.parse_compound_list(false), arith) {
                        (Err(e), Some(line)) if e.incomplete && e.msg.starts_with("syntax error") => return self.eof_quote(')', line),
                        (b, _) => b?,
                    };
                    self.skip_ws_nl();
                    if self.peek() != Some(')') {
                        return if self.at_eof() { self.eof_err(" (expected `)')") } else { self.unexpected() };
                    }
                    self.bump();
                    Node::Subshell { body: Box::new(body), redirs: Vec::new() }
                } else {
                    return self.parse_simple();
                }
            }
        };
        self.parse_trailing_redirs(&mut node)?;
        Ok(node)
    }

    /// `coproc [NAME] compound-command` or `coproc command args`.
    fn parse_coproc(&mut self) -> PResult<Node> {
        self.eat_reserved("coproc");
        let compound = Self::at_compound;
        self.skip_blanks();
        let mut name = Word::lit("COPROC");
        if !compound(self) {
            let (pos, line) = (self.pos, self.line);
            let w = self.read_word(Mode::Normal)?;
            self.skip_blanks();
            match w {
                Some(w) if compound(self) => name = w,
                _ => (self.pos, self.line) = (pos, line),
            }
        }
        if self.at_eof() || matches!(self.peek(), Some('\n' | ';' | '&' | '|' | ')')) {
            return self.unexpected();
        }
        Ok(Node::Coproc { name, body: Box::new(self.parse_command()?) })
    }

    fn parse_trailing_redirs(&mut self, node: &mut Node) -> PResult<()> {
        loop {
            self.skip_blanks();
            match self.try_redir()? {
                Some(r) => {
                    if let Some(v) = node.redirs_mut() {
                        v.push(r);
                    }
                }
                None => break,
            }
        }
        Ok(())
    }

    fn parse_if(&mut self) -> PResult<Node> {
        self.eat_reserved("if");
        let mut clauses = Vec::new();
        let cond = self.parse_compound_list(false)?;
        self.expect_reserved("then")?;
        let body = self.parse_compound_list(false)?;
        clauses.push((cond, body));
        let mut else_ = None;
        loop {
            self.skip_ws_nl();
            if self.eat_reserved("elif") {
                let c = self.parse_compound_list(false)?;
                self.expect_reserved("then")?;
                let b = self.parse_compound_list(false)?;
                clauses.push((c, b));
            } else if self.eat_reserved("else") {
                else_ = Some(Box::new(self.parse_compound_list(false)?));
                self.expect_reserved("fi")?;
                break;
            } else {
                self.expect_reserved("fi")?;
                break;
            }
        }
        Ok(Node::If { clauses, else_, redirs: Vec::new() })
    }

    fn parse_loop(&mut self, until: bool) -> PResult<Node> {
        self.eat_reserved(if until { "until" } else { "while" });
        let cond = self.parse_compound_list(false)?;
        self.expect_reserved("do")?;
        let body = self.parse_compound_list(false)?;
        self.expect_reserved("done")?;
        Ok(Node::Loop { until, cond: Box::new(cond), body: Box::new(body), redirs: Vec::new() })
    }

    fn parse_do_body(&mut self) -> PResult<Node> {
        self.skip_ws_nl();
        if self.eat_reserved("{") {
            let body = self.parse_compound_list(false)?;
            self.expect_reserved("}")?;
            return Ok(body);
        }
        self.expect_reserved("do")?;
        let body = self.parse_compound_list(false)?;
        self.expect_reserved("done")?;
        Ok(body)
    }

    fn read_name(&mut self) -> Option<String> {
        if !self.peek().is_some_and(is_name_start) {
            return None;
        }
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if is_name_char(c) {
                s.push(c);
                self.bump();
            } else {
                break;
            }
        }
        if s == "BASH_COMMAND" {
            COMMAND_ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Some(s)
    }

    /// The word behind an alias that ends in a blank may be one, too.
    fn next_alias(&mut self) {
        if self.alias_next.is_some_and(|end| self.pos >= end) {
            self.alias_next = None;
            while self.try_alias() {}
            self.skip_blanks();
        }
    }

    fn parse_for_list(&mut self) -> PResult<Option<Vec<Word>>> {
        // after NAME: [newlines] [in words] (; | newline)
        let save = (self.pos, self.line);
        self.skip_ws_nl();
        self.next_alias();
        if self.eat_reserved("in") {
            let mut words = Vec::new();
            loop {
                self.skip_blanks();
                self.next_alias();
                match self.peek() {
                    None | Some('\n') | Some(';') => break,
                    _ => {}
                }
                match self.read_word(Mode::Normal)? {
                    Some(w) => words.push(w),
                    None => return self.unexpected(),
                }
            }
            if self.peek() == Some(';') {
                self.bump();
            }
            return Ok(Some(words));
        }
        // no `in`
        if self.pos == save.0 {
            self.skip_blanks();
            if self.peek() == Some(';') {
                self.bump();
            }
        }
        Ok(None)
    }

    fn parse_for(&mut self) -> PResult<Node> {
        let line = self.line;
        self.eat_reserved("for");
        self.skip_blanks();
        if self.starts_with("((") {
            let end = match self.find_arith_end(self.pos + 2) {
                Some(e) => e,
                None => return self.eof_err(""),
            };
            let text: String = self.src[self.pos + 2..end].iter().collect();
            while self.pos < end + 2 {
                self.bump();
            }
            let parts: Vec<&str> = split_arith_for(&text);
            if parts.len() != 3 {
                // (Two lines of bash's, where others have the line of the script.)
                let what = if parts.len() < 3 { "arithmetic expression required" } else { "`;' unexpected" };
                return Err(ParseError { msg: format!("syntax error: {what}\u{1}syntax error: `(({text}))'"), line: self.line, incomplete: false, recover: false });
            }
            let mut init = Parser::parse_arith_word(parts[0], line)?;
            let mut cond = Parser::parse_arith_word(parts[1], line)?;
            let mut step = Parser::parse_arith_word(parts[2], line)?;
            if self.raw_words > 0 {
                // (Blanks at the end stay when it is printed.)
                let raw = |s: &str| Some(Arc::new(s.trim_start().to_string()));
                (init.raw, cond.raw, step.raw) = (raw(parts[0]), raw(parts[1]), raw(parts[2]));
            }
            self.skip_blanks();
            if self.peek() == Some(';') {
                self.bump();
            }
            let body = self.parse_do_body()?;
            return Ok(Node::ArithFor { line, init, cond, step, body: Box::new(body), redirs: Vec::new() });
        }
        self.next_alias();
        // An invalid name fails the loop at run time (bash).
        let var = match self.read_name() {
            Some(mut v) => {
                // i.j: the rest of the word makes it invalid.
                while let Some(c) = self.peek() {
                    if c.is_whitespace() || is_meta(c) {
                        break;
                    }
                    v.push(c);
                    self.bump();
                }
                v
            }
            None => {
                let mut v = String::new();
                while let Some(c) = self.peek() {
                    if c.is_whitespace() || is_meta(c) {
                        break;
                    }
                    v.push(c);
                    self.bump();
                }
                if v.is_empty() {
                    return self.unexpected();
                }
                v
            }
        };
        let list = self.parse_for_list()?;
        let body = self.parse_do_body()?;
        Ok(Node::For { var, list, body: Box::new(body), redirs: Vec::new(), line })
    }

    fn parse_select(&mut self) -> PResult<Node> {
        self.eat_reserved("select");
        self.skip_blanks();
        let var = match self.read_name() {
            Some(v) => v,
            None => return self.unexpected(),
        };
        let list = self.parse_for_list()?;
        let body = self.parse_do_body()?;
        Ok(Node::Select { var, list, body: Box::new(body), redirs: Vec::new() })
    }

    fn parse_case(&mut self) -> PResult<Node> {
        let line = self.line;
        self.eat_reserved("case");
        self.skip_blanks();
        let subject = match self.read_word(Mode::Normal)? {
            Some(w) => w,
            None => return self.unexpected(),
        };
        self.expect_reserved("in")?;
        let mut arms = Vec::new();
        loop {
            self.skip_ws_nl();
            if self.eat_reserved("esac") {
                break;
            }
            if self.at_eof() {
                return self.eof_err(" (expected `esac')");
            }
            if self.peek() == Some('(') {
                self.bump();
            }
            let mut patterns = Vec::new();
            loop {
                self.skip_blanks();
                match self.read_word(Mode::Normal)? {
                    Some(w) => patterns.push(w),
                    None => return self.unexpected(),
                }
                self.skip_blanks();
                if self.peek() == Some('|') {
                    self.bump();
                    continue;
                }
                break;
            }
            if self.peek() != Some(')') {
                return self.unexpected();
            }
            self.bump();
            let body = self.parse_compound_list(true)?;
            self.skip_ws_nl();
            let term = if self.eat(";;&") {
                CaseTerm::Continue
            } else if self.eat(";;") {
                CaseTerm::Break
            } else if self.eat(";&") {
                CaseTerm::FallThrough
            } else if self.peek_reserved() == Some("esac") {
                CaseTerm::Break
            } else if self.at_eof() {
                return self.eof_err(" (expected `esac')");
            } else {
                return self.unexpected();
            };
            arms.push(CaseArm { patterns, body, term });
        }
        Ok(Node::Case { line, subject, arms, redirs: Vec::new() })
    }

    fn parse_function_kw(&mut self) -> PResult<Node> {
        let def_line = self.line;
        self.eat_reserved("function");
        self.skip_blanks();
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if is_meta(c) {
                break;
            }
            name.push(c);
            self.bump();
        }
        if name.is_empty() {
            return if self.at_eof() { self.err("syntax error near unexpected token `newline'") } else { self.unexpected() };
        }
        self.skip_blanks();
        if self.peek() == Some('(') {
            self.bump();
            self.skip_blanks();
            if self.peek() != Some(')') {
                return self.unexpected();
            }
            self.bump();
        }
        self.skip_ws_nl();
        let body = self.parse_function_body();
        Ok(Node::FuncDef { name, body: Arc::new(body?), line: def_line, end: self.line })
    }

    /// `{ ...; }` and the other compound commands, but not `f() echo x`.
    fn parse_function_body(&mut self) -> PResult<Node> {
        if self.at_eof() {
            return self.eof_err("");
        }
        if !self.at_compound() {
            return self.unexpected();
        }
        self.raw_words += 1;
        let body = self.parse_command();
        self.raw_words -= 1;
        body
    }

    fn at_compound(&self) -> bool {
        self.peek() == Some('(') || matches!(self.peek_reserved(), Some("if" | "while" | "until" | "for" | "select" | "case" | "{" | "[["))
    }

    // ------------------------------------------------------------ [[ ]]

    fn parse_cond(&mut self) -> PResult<Node> {
        let line = self.line;
        self.eat_reserved("[[");
        let expr = self.cond_or()?;
        self.skip_ws_nl();
        if !self.eat("]]") {
            return if self.at_eof() { self.eof_err(" (expected `]]')") } else { self.unexpected() };
        }
        Ok(Node::Cond { expr, redirs: Vec::new(), line })
    }

    fn cond_or(&mut self) -> PResult<CondExpr> {
        let mut a = self.cond_and()?;
        loop {
            self.skip_ws_nl();
            if self.eat("||") {
                let b = self.cond_and()?;
                a = CondExpr::Or(Box::new(a), Box::new(b));
            } else {
                return Ok(a);
            }
        }
    }

    fn cond_and(&mut self) -> PResult<CondExpr> {
        let mut a = self.cond_not()?;
        loop {
            self.skip_ws_nl();
            if self.eat("&&") {
                let b = self.cond_not()?;
                a = CondExpr::And(Box::new(a), Box::new(b));
            } else {
                return Ok(a);
            }
        }
    }

    fn cond_not(&mut self) -> PResult<CondExpr> {
        self.skip_ws_nl();
        if self.peek() == Some('!') && self.peek_at(1).is_none_or(|c| c == ' ' || c == '\t') {
            self.bump();
            let e = self.cond_not()?;
            return Ok(CondExpr::Not(Box::new(e)));
        }
        self.cond_primary()
    }

    fn cond_primary(&mut self) -> PResult<CondExpr> {
        self.skip_ws_nl();
        if self.peek() == Some('(') {
            self.bump();
            let e = self.cond_or()?;
            self.skip_ws_nl();
            if self.peek() != Some(')') {
                return self.unexpected();
            }
            self.bump();
            return Ok(CondExpr::Group(Box::new(e)));
        }
        if self.starts_with("]]") {
            return self.unexpected();
        }
        let w1 = match self.read_word(Mode::Normal)? {
            Some(w) => w,
            None => return self.unexpected(),
        };
        self.skip_blanks();
        let p1 = w1.as_plain();
        // binary operator?
        let op: Option<String> = if self.peek() == Some('<') || self.peek() == Some('>') {
            let c = self.bump().unwrap();
            Some(c.to_string())
        } else if self.starts_with("]]") || self.starts_with("&&") || self.starts_with("||") || self.peek() == Some(')') || self.peek() == Some('\n') {
            None
        } else {
            let save = (self.pos, self.line);
            let t = self.read_word(Mode::Normal)?.and_then(|w| w.as_plain());
            match t.as_deref() {
                Some("==" | "=" | "!=" | "=~" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-nt" | "-ot" | "-ef") => t,
                _ => {
                    self.pos = save.0;
                    self.line = save.1;
                    None
                }
            }
        };
        if let Some(op) = op {
            self.skip_blanks();
            if self.starts_with("]]") && p1.as_deref().is_some_and(|p| p.len() == 2 && p.starts_with('-')) {
                return Ok(CondExpr::Unary(p1.unwrap_or_default(), Word::lit(&op)));
            }
            let w2 = if op == "=~" { self.read_regex_word()? } else { self.read_word(Mode::Normal)? };
            let w2 = match w2 {
                Some(w) => w,
                None => return self.unexpected(),
            };
            return Ok(CondExpr::Binary(op, w1, w2));
        }
        if let Some(p) = &p1 {
            if p.len() == 2 && p.starts_with('-') && !self.starts_with("]]") && !self.starts_with("&&") && !self.starts_with("||") && self.peek() != Some(')') {
                let w2 = match self.read_word(Mode::Normal)? {
                    Some(w) => w,
                    None => return self.unexpected(),
                };
                return Ok(CondExpr::Unary(p.clone(), w2));
            }
        }
        Ok(CondExpr::Word(w1))
    }

    /// RHS of =~: parentheses and | are part of the word.
    fn read_regex_word(&mut self) -> PResult<Option<Word>> {
        let mut b = WordBuilder::default();
        let mut depth = 0i32;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => break,
            };
            if depth == 0 && (c == ' ' || c == '\t' || c == '\n') {
                break;
            }
            // `]]`, `&&` and `||` end the test only as words of their own:
            // [[:space:]] inside the regex is part of it (bash).
            if depth == 0 && b.is_empty() && (self.starts_with("]]") || self.starts_with("&&") || self.starts_with("||")) {
                break;
            }
            match c {
                '(' => {
                    depth += 1;
                    b.lit(c);
                    self.bump();
                }
                ')' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    b.lit(c);
                    self.bump();
                }
                '\\' | '\'' | '"' | '$' | '`' => {
                    if !self.read_special(&mut b, Mode::Normal)? {
                        b.lit(c);
                        self.bump();
                    }
                }
                _ => {
                    b.lit(c);
                    self.bump();
                }
            }
        }
        Ok(b.finish())
    }

    // ------------------------------------------------------------ simple commands

    fn parse_simple(&mut self) -> PResult<Node> {
        let line = self.line;
        let mut assigns: Vec<Assign> = Vec::new();
        let mut words: Vec<Word> = Vec::new();
        let mut redirs: Vec<Redir> = Vec::new();
        let mut decl = false;
        loop {
            self.skip_blanks();
            if let Some(r) = self.try_redir()? {
                redirs.push(r);
                continue;
            }
            match self.peek() {
                None | Some('\n') | Some(';') | Some('&') | Some('|') | Some(')') => break,
                Some('(') => {
                    // function definition: name ( )
                    if words.len() == 1 && assigns.is_empty() && redirs.is_empty() {
                        // (`$x-f() { ...; }` has a name that is none, once it runs.)
                        let odd = words[0].parts.iter().any(|p| matches!(p, WordPart::Param(_) | WordPart::CmdSub(_)));
                        if let Some(name) = words[0].as_plain().or_else(|| odd.then(|| super::print::word(&words[0]))) {
                            self.bump();
                            self.skip_blanks();
                            if self.peek() != Some(')') {
                                return self.unexpected();
                            }
                            self.bump();
                            self.skip_ws_nl();
                            let body = self.parse_function_body();
                            return Ok(Node::FuncDef { name, body: Arc::new(body?), line, end: self.line });
                        }
                    }
                    return self.unexpected();
                }
                _ => {}
            }
            let after_blank_alias = self.alias_next.is_some_and(|end| self.pos >= end);
            if (words.is_empty() || after_blank_alias) && self.aliases.is_some() {
                if after_blank_alias {
                    self.alias_next = None;
                }
                if self.try_alias() {
                    // The command's first word: parse again, so an alias can
                    // give a keyword or `(`.
                    if words.is_empty() && assigns.is_empty() && redirs.is_empty() {
                        // Nothing may be left of it: `alias x='# no'`.
                        self.skip_blanks();
                        if matches!(self.peek(), None | Some('\n')) {
                            return Ok(Node::Simple { assigns, words, redirs, line });
                        }
                        return self.parse_command();
                    }
                    // (Its first word may be one as well.)
                    while self.try_alias() {}
                    continue;
                }
            }
            // name[i + 1]=v: blanks inside the subscript belong to the word.
            if words.is_empty() || decl {
                self.subscript_blanks = self.assign_subscript_end();
            }
            let wstart = self.pos;
            let w = self.read_word(Mode::Normal);
            self.subscript_blanks = None;
            let w = match w? {
                Some(w) => w,
                None => return self.unexpected(),
            };
            if words.is_empty() || decl {
                let is_eval = words.first().and_then(|w| w.as_plain()).as_deref() == Some("eval");
                // declare x={1,2}: braces make ordinary words of it.
                let plain = decl && super::expand::has_braces(&w) && super::expand::brace_expand(&w).len() > 1;
                if let Some(a) = if plain { None } else { self.split_assignment(&w)? } {
                    if is_eval {
                        // eval name=(...): eval gets the text as written. A
                        // plain eval x=\$y word stays an ordinary word.
                        // (As one word: what is in it expands.)
                        if matches!(a.value, AssignValue::Array(_)) {
                            let t: String = self.src[wstart.min(self.pos)..self.pos].iter().collect();
                            let mut sub = Parser::new(&t, line);
                            sub.posix = self.posix;
                            sub.subscript_blanks = Some(sub.src.len());
                            words.push(sub.read_word(Mode::Embedded)?.unwrap_or_default());
                        } else {
                            words.push(w);
                        }
                    } else if decl {
                        // keep as a word for the declaration builtin
                        words.push(assign_to_word(a));
                    } else {
                        assigns.push(a);
                    }
                    continue;
                }
            }
            if words.is_empty() {
                if let Some(p) = w.as_plain() {
                    // eval takes name=(...) words too (bash).
                    decl = matches!(p.as_str(), "declare" | "typeset" | "local" | "export" | "readonly" | "alias" | "eval" | "let");
                }
            }
            // bash: an argument that looks like an assignment gets tilde
            // expansion after = and : (not in POSIX mode).
            let w = if !words.is_empty() && !self.posix { tilde_in_assign_arg(w) } else { w };
            words.push(w);
        }
        if assigns.is_empty() && words.is_empty() && redirs.is_empty() {
            return self.unexpected();
        }
        Ok(Node::Simple { assigns, words, redirs, line })
    }

    /// Expand an alias at the current position, if any.
    fn try_alias(&mut self) -> bool {
        let aliases = match &self.aliases {
            Some(a) => a.clone(),
            None => return false,
        };
        let mut i = self.pos;
        let mut name = String::new();
        while let Some(&c) = self.src.get(i) {
            if is_meta(c) || matches!(c, '\'' | '"' | '\\' | '$' | '`') {
                if !is_meta(c) {
                    return false;
                }
                break;
            }
            name.push(c);
            i += 1;
        }
        if name.is_empty() {
            return false;
        }
        self.alias_guard.retain(|(_, end)| *end > self.pos);
        if self.alias_guard.iter().any(|(n, _)| *n == name) {
            return false;
        }
        let value = match aliases.get(&name) {
            Some(v) => v.clone(),
            None => return false,
        };
        let mut vchars: Vec<char> = value.chars().collect();
        // (Its last word ends there: `alias x='echo 0'; x>&2` writes a 0.)
        if vchars.last().is_some_and(char::is_ascii_digit) && matches!(self.src.get(i), Some('<' | '>')) {
            vchars.push(' ');
        }
        let old_len = i - self.pos;
        let delta = vchars.len() as isize - old_len as isize;
        self.src.splice(self.pos..i, vchars.iter().copied());
        let adj = |p: usize, at: usize| if p >= at { (p as isize + delta) as usize } else { p };
        let at = i;
        for g in self.alias_guard.iter_mut() {
            g.1 = adj(g.1, at);
        }
        self.heredoc_nl = self.heredoc_nl.map(|p| adj(p, at));
        self.heredoc_resume = self.heredoc_resume.map(|p| adj(p, at));
        self.alias_guard.push((name, self.pos + vchars.len()));
        self.alias_end = if self.alias_end > self.pos { adj(self.alias_end, at) } else { self.pos + vchars.len() };
        if value.ends_with(' ') || value.ends_with('\t') {
            self.alias_next = Some(self.pos + vchars.len());
        }
        true
    }

    /// A prompt: a text with expansions in it.
    pub fn text_word(text: &str, line: u32) -> PResult<Word> {
        // (Between double quotes: a `\"` is a quote.)
        let (mut t, mut it) = (String::with_capacity(text.len()), text.chars().peekable());
        while let Some(c) = it.next() {
            match (c, it.peek()) {
                ('\\', Some('"')) => continue,
                ('\\', Some('\\')) => t.extend([c, it.next().unwrap_or(c)]),
                _ => t.push(c),
            }
        }
        let parts = Parser::new("", line).expanded_text(&t, line, false)?;
        Ok(Word { raw: None, parts })
    }

    /// A text that is one word, whatever blanks are in it.
    pub fn one_word(text: &str, line: u32) -> PResult<Word> {
        let mut sub = Parser::new(text, line);
        sub.subscript_blanks = Some(sub.src.len());
        Ok(sub.read_word(Mode::Embedded)?.unwrap_or_default())
    }

    /// For `set -k`: the assignment in a word behind the command, if it is one.
    pub fn late_assignment(w: &Word, line: u32) -> Option<Assign> {
        Parser::new("", line).split_assignment(w).ok().flatten()
    }

    /// Recognise `NAME=value`, `NAME+=value`, `NAME[idx]=value`, `NAME=(...)`.
    fn split_assignment(&mut self, w: &Word) -> PResult<Option<Assign>> {
        let first = match w.parts.first() {
            Some(WordPart::Lit(s)) => s,
            _ => return Ok(None),
        };
        let chars: Vec<char> = first.chars().collect();
        if chars.is_empty() || !is_name_start(chars[0]) {
            return Ok(None);
        }
        let mut i = 0;
        while i < chars.len() && is_name_char(chars[i]) {
            i += 1;
        }
        let name: String = chars[..i].iter().collect();
        let mut index: Option<Word> = None;
        // Locate '=' (possibly after [index]) — returns (part idx, char idx after '=').
        let (eq_part, eq_char, append);
        if i < chars.len() && chars[i] == '[' {
            // find matching ']' followed by '=' or '+=' across parts
            let mut depth = 0;
            let mut idx_parts: Vec<WordPart> = Vec::new();
            let mut cur = String::new();
            let mut found = None;
            'outer: for (pi, part) in w.parts.iter().enumerate() {
                match part {
                    WordPart::Lit(s) => {
                        let cs: Vec<char> = s.chars().collect();
                        let start = if pi == 0 { i + 1 } else { 0 };
                        let mut k = start;
                        while k < cs.len() {
                            let c = cs[k];
                            if c == '[' {
                                depth += 1;
                            } else if c == ']' {
                                if depth == 0 {
                                    if k + 1 < cs.len() && cs[k + 1] == '=' {
                                        found = Some((pi, k + 2, false));
                                        break 'outer;
                                    }
                                    if k + 2 < cs.len() && cs[k + 1] == '+' && cs[k + 2] == '=' {
                                        found = Some((pi, k + 3, true));
                                        break 'outer;
                                    }
                                    return Ok(None);
                                }
                                depth -= 1;
                            }
                            cur.push(c);
                            k += 1;
                        }
                    }
                    other => {
                        if pi == 0 {
                            return Ok(None);
                        }
                        if !cur.is_empty() {
                            idx_parts.push(WordPart::Lit(std::mem::take(&mut cur)));
                        }
                        idx_parts.push(other.clone());
                    }
                }
            }
            let (p, c, a) = match found {
                Some(f) => f,
                None => return Ok(None),
            };
            if !cur.is_empty() {
                idx_parts.push(WordPart::Lit(cur));
            }
            index = Some(Word { raw: None, parts: idx_parts });
            eq_part = p;
            eq_char = c;
            append = a;
        } else if i < chars.len() && chars[i] == '=' {
            eq_part = 0;
            eq_char = i + 1;
            append = false;
        } else if i + 1 < chars.len() && chars[i] == '+' && chars[i + 1] == '=' {
            eq_part = 0;
            eq_char = i + 2;
            append = true;
        } else {
            return Ok(None);
        }
        // Value = rest of the word.
        let mut vparts: Vec<WordPart> = Vec::new();
        if let WordPart::Lit(s) = &w.parts[eq_part] {
            let rest: String = s.chars().skip(eq_char).collect();
            if !rest.is_empty() {
                vparts.push(WordPart::Lit(rest));
            }
        }
        vparts.extend(w.parts[eq_part + 1..].iter().cloned());
        // Array literal?
        if vparts.is_empty() && self.peek() == Some('(') {
            let start = self.pos;
            self.bump();
            let elems = self.parse_array_elems()?;
            // x=(4*3)/2 is a value like others.
            if self.peek().is_some_and(|c| !is_meta(c)) {
                let text: String = self.src[start..self.pos].iter().collect();
                let mut parts = vec![WordPart::Lit(text)];
                parts.extend(self.read_word(Mode::Normal)?.map(|w| w.parts).unwrap_or_default());
                return Ok(Some(Assign { raw: None, name, index, append, value: AssignValue::Scalar(Word { raw: None, parts }) }));
            }
            // The source text runs on to the closing parenthesis.
            let raw = w.raw.as_ref().map(|r| {
                let end = self.pos.min(self.src.len());
                let t: String = self.src[start.min(end)..end].iter().collect();
                Arc::new(format!("{r}{t}"))
            });
            return Ok(Some(Assign { raw, name, index, append, value: AssignValue::Array(elems) }));
        }
        let value = Word { raw: None, parts: tilde_in_assignment(vparts) };
        Ok(Some(Assign { raw: w.raw.clone(), name, index, append, value: AssignValue::Scalar(value) }))
    }

    fn parse_array_elems(&mut self) -> PResult<Vec<ArrayElem>> {
        let mut elems = Vec::new();
        loop {
            self.skip_ws_nl();
            match self.peek() {
                None => {
                    let mut e = self.eof_quote::<()>(')', self.line).unwrap_err();
                    e.recover = true;
                    return Err(e);
                }
                Some(')') => {
                    self.bump();
                    break;
                }
                _ => {}
            }
            // [key with blanks]=value
            self.subscript_blanks = self.elem_subscript_end();
            let w = self.read_word(Mode::Normal);
            self.subscript_blanks = None;
            let w = match w? {
                Some(w) => w,
                None => {
                    let mut e = self.unexpected::<()>().unwrap_err();
                    e.recover = !e.incomplete;
                    return Err(e);
                }
            };
            // [key]=value or [key]+=value (the key may be quoted or expanded).
            if let Some(el) = split_keyed_elem(&w) {
                elems.push(el);
                continue;
            }
            elems.push(ArrayElem { key: None, value: w, append: false });
        }
        Ok(elems)
    }

    fn try_redir(&mut self) -> PResult<Option<Redir>> {
        let save = (self.pos, self.line);
        let mut fd: Option<u32> = None;
        let mut fd_var: Option<String> = None;
        // {name}>file
        if self.peek() == Some('{') {
            let mut i = self.pos + 1;
            let mut name = String::new();
            while let Some(&c) = self.src.get(i) {
                if c.is_ascii_alphanumeric() || c == '_' {
                    name.push(c);
                    i += 1;
                } else {
                    break;
                }
            }
            let named = is_name(&name);
            // {a[1]}>&-
            if named && self.src.get(i) == Some(&'[') {
                if let Some(len) = self.src[i..].iter().position(|&c| c == ']') {
                    name.extend(&self.src[i..=i + len]);
                    i += len + 1;
                }
            }
            if self.src.get(i) == Some(&'}') && matches!(self.src.get(i + 1), Some('<') | Some('>')) && named {
                while self.pos <= i {
                    self.bump();
                }
                fd_var = Some(name);
            } else {
                return Ok(None);
            }
        }
        if fd_var.is_none() && self.peek().is_some_and(|c| c.is_ascii_digit()) {
            let mut n = String::new();
            let mut i = self.pos;
            while let Some(&c) = self.src.get(i) {
                if c.is_ascii_digit() {
                    n.push(c);
                    i += 1;
                } else {
                    break;
                }
            }
            if matches!(self.src.get(i), Some('<') | Some('>')) && n.len() <= 4 {
                fd = n.parse().ok();
                while self.pos < i {
                    self.bump();
                }
            } else {
                return Ok(None);
            }
        }
        let op = if fd.is_none() && self.starts_with("&>>") {
            self.eat("&>>");
            RedirOp::AppendErr
        } else if fd.is_none() && self.starts_with("&>") {
            self.eat("&>");
            RedirOp::OutErr
        } else if self.starts_with("<<<") {
            self.eat("<<<");
            RedirOp::HereStr
        } else if self.starts_with("<<") {
            self.eat("<<");
            RedirOp::HereDoc
        } else if self.starts_with("<>") {
            self.eat("<>");
            RedirOp::InOut
        } else if self.starts_with("<&") {
            self.eat("<&");
            RedirOp::DupIn
        } else if self.starts_with("<(") {
            self.pos = save.0;
            self.line = save.1;
            return Ok(None);
        } else if self.starts_with("<") {
            self.eat("<");
            RedirOp::In
        } else if self.starts_with(">>") {
            self.eat(">>");
            RedirOp::Append
        } else if self.starts_with(">|") {
            self.eat(">|");
            RedirOp::Clobber
        } else if self.starts_with(">&") {
            self.eat(">&");
            RedirOp::DupOut
        } else if self.starts_with(">(") {
            self.pos = save.0;
            self.line = save.1;
            return Ok(None);
        } else if self.starts_with(">") {
            self.eat(">");
            RedirOp::Out
        } else {
            self.pos = save.0;
            self.line = save.1;
            return Ok(None);
        };
        let strip = op == RedirOp::HereDoc && self.eat("-");
        self.skip_blanks();
        let from = self.pos;
        let mut target = match self.read_word(Mode::Normal)? {
            Some(w) => w,
            None => {
                return if self.at_eof() {
                    self.eof_err("")
                } else {
                    self.unexpected()
                };
            }
        };
        let mut heredoc = None;
        if op == RedirOp::HereDoc {
            // (With an expansion in it: that text.)
            let plain = target.parts.iter().all(|p| matches!(p, WordPart::Lit(_) | WordPart::Quoted(_) | WordPart::DQuoted(_)));
            let delim = if plain { target.unquoted_text() } else { self.src[from.min(self.pos)..self.pos].iter().collect() };
            let delim = if strip { delim.trim_start_matches('\t').to_string() } else { delim };
            let quoted = target.has_quotes();
            heredoc = Some(self.read_heredoc(&delim, strip, quoted)?);
            // declare -f prints `<<-` from the delimiter's text.
            if strip {
                if let Some(r) = target.raw.take() {
                    target.raw = Some(Arc::new(format!("-{r}")));
                }
            }
        }
        Ok(Some(Redir { fd, op, target, heredoc, fd_var, line: self.line }))
    }

    /// At `name[...]=` or `name[...]+=`: where the subscript's `]` is.
    fn assign_subscript_end(&self) -> Option<usize> {
        let s = &self.src;
        let mut i = self.pos;
        if !s.get(i).is_some_and(|&c| is_name_start(c)) {
            return None;
        }
        while s.get(i).is_some_and(|&c| is_name_char(c)) {
            i += 1;
        }
        if s.get(i) != Some(&'[') {
            return None;
        }
        self.subscript_end_from(i)
    }

    /// An array literal element `[...]=` / `[...]+=`: where its `]` is.
    fn elem_subscript_end(&self) -> Option<usize> {
        if self.src.get(self.pos) != Some(&'[') {
            return None;
        }
        self.subscript_end_from(self.pos)
    }

    fn subscript_end_from(&self, mut i: usize) -> Option<usize> {
        let s = &self.src;
        let (mut depth, mut q) = (0i32, None::<char>);
        while let Some(&c) = s.get(i) {
            match q {
                Some(x) => {
                    if c == x {
                        q = None;
                    } else if c == '\\' && x == '"' {
                        i += 1;
                    }
                }
                None => match c {
                    '\'' | '"' => q = Some(c),
                    '\\' => i += 1,
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            let next = s.get(i + 1).copied();
                            let ok = next == Some('=') || (next == Some('+') && s.get(i + 2) == Some(&'='));
                            return ok.then_some(i);
                        }
                    }
                    '\n' => return None,
                    _ => {}
                },
            }
            i += 1;
        }
        None
    }

    /// The text that wasn't parsed yet.
    pub fn rest(&self) -> String {
        self.src[self.pos.min(self.src.len())..].iter().collect()
    }

    /// At the beginning of a line.
    pub fn at_line(&self) -> bool {
        self.pos == 0 || self.src.get(self.pos - 1) == Some(&'\n')
    }

    /// After a recoverable syntax error: drop the rest of the line.
    pub fn skip_line(&mut self) {
        while let Some(c) = self.bump() {
            if c == '\n' {
                break;
            }
        }
    }

    /// The newline that ends the command line at `from`, where heredoc
    /// bodies start: not one inside quotes or after a backslash.
    fn command_end_nl(&self, from: usize) -> usize {
        let s = &self.src;
        let (mut i, mut sq, mut dq, mut boundary) = (from, false, false, true);
        while i < s.len() {
            let c = s[i];
            if sq {
                if c == '\'' {
                    sq = false;
                }
                i += 1;
                continue;
            }
            if c == '\\' {
                i += 2;
                boundary = false;
                continue;
            }
            if dq {
                if c == '"' {
                    dq = false;
                }
                i += 1;
                continue;
            }
            match c {
                '\'' => sq = true,
                '"' => dq = true,
                '\n' => return i,
                '#' if boundary => {
                    while i < s.len() && s[i] != '\n' {
                        i += 1;
                    }
                    return i;
                }
                _ => {}
            }
            boundary = matches!(c, ' ' | '\t' | ';' | '&' | '|' | '(' | ')' | '<' | '>');
            i += 1;
        }
        s.len()
    }

    fn read_heredoc(&mut self, delim: &str, strip: bool, quoted: bool) -> PResult<Word> {
        let start = match self.heredoc_resume {
            Some(r) => r,
            None => {
                let i = self.command_end_nl(self.pos);
                if i >= self.src.len() {
                    if self.interactive {
                        return self.eof_err(" (here-document)");
                    }
                    self.heredoc_nl = None;
                    // No body at all.
                    return Ok(Word::default());
                }
                self.heredoc_nl = Some(i);
                i + 1
            }
        };
        let mut body = String::new();
        let mut i = start;
        let mut found = false;
        while i < self.src.len() {
            let ls = i;
            while i < self.src.len() && self.src[i] != '\n' {
                i += 1;
            }
            let mut line: String = self.src[ls..i].iter().collect();
            let had_nl = i < self.src.len();
            if had_nl {
                i += 1;
            }
            // `END\` goes on in the next line: that is not the end.
            while !quoted && line.ends_with('\\') && line.chars().rev().take_while(|&c| c == '\\').count() % 2 == 1 && i < self.src.len() {
                line.push('\n');
                while i < self.src.len() && self.src[i] != '\n' {
                    line.push(self.src[i]);
                    i += 1;
                }
                i += (i < self.src.len()) as usize;
            }
            let check = if strip { line.trim_start_matches('\t') } else { line.as_str() };
            if check == delim || (!quoted && check.contains("\\\n") && check.replace("\\\n", "") == delim) {
                found = true;
                break;
            }
            // `$(cat <<E` that ends in `E)`.
            if self.comsubs > 0 && check.strip_prefix(delim).is_some_and(|r| r.contains(')')) {
                i = ls + (line.chars().count() - check.chars().count()) + delim.chars().count();
                break;
            }
            body.push_str(check);
            body.push('\n');
        }
        if !found && self.interactive {
            return self.eof_err(" (here-document)");
        }
        if !found {
            // (The last line, whether or not a newline ends it.)
            let end = i - (i > self.pos && self.src[i - 1] == '\n') as usize;
            let last = self.line + self.src[self.pos..end].iter().filter(|&&c| c == '\n').count() as u32;
            self.warnings.push((last, format!("here-document at line {} delimited by end-of-file (wanted `{delim}')", self.line)));
        }
        self.heredoc_resume = Some(i);
        self.heredocs.push((start, i));
        let raw = if self.raw_words > 0 { Some(Arc::new(body.clone())) } else { None };
        if quoted {
            return Ok(Word { raw, parts: vec![WordPart::Quoted(body)] });
        }
        let parts = self.expanded_text(&body, self.line + 1, false)?;
        Ok(Word { raw, parts })
    }

    /// Text in which only `$`, backquotes and backslashes mean something
    /// (`quotes`: a `"` is dropped).
    fn expanded_text(&self, body: &str, line: u32, quotes: bool) -> PResult<Vec<WordPart>> {
        let mut sub = Parser::new(body, line);
        // ${x:+'$y'} is as in "...".
        sub.dq_depth = 1;
        sub.here = !quotes;
        sub.aliases = self.aliases.clone();
        sub.posix = self.posix;
        let mut b = WordBuilder::default();
        while !sub.at_eof() {
            let c = sub.peek().unwrap();
            if quotes && c == '"' {
                sub.bump();
            } else if !sub.read_special(&mut b, Mode::Heredoc)? {
                b.quoted(c);
                sub.bump();
            }
        }
        let w = b.finish().map(|mut w| {
            // In heredocs, plain text is never globbed: mark literals as quoted.
            for p in w.parts.iter_mut() {
                if let WordPart::Lit(s) = p {
                    *p = WordPart::Quoted(std::mem::take(s));
                }
            }
            w
        }).unwrap_or_default();
        Ok(w.parts)
    }

    // ------------------------------------------------------------ words

    /// Read one word. Returns None if no word starts here.
    fn read_word(&mut self, mode: Mode) -> PResult<Option<Word>> {
        let mut b = WordBuilder::default();
        let start = self.pos;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => break,
            };
            // bash extended pattern groups: @(a|b) ?(..) *(..) +(..) !(..).
            // (`!(` starting a pipeline is the `!` keyword, read before.)
            if mode == Mode::Normal && matches!(c, '@' | '?' | '*' | '+' | '!') && self.peek_at(1) == Some('(') && self.read_extglob(&mut b)? {
                continue;
            }
            if is_meta(c) && self.subscript_blanks.is_some_and(|e| self.pos < e) {
                b.lit(c);
                self.bump();
                continue;
            }
            if mode == Mode::Normal && is_meta(c) {
                if (c == '<' || c == '>') && self.peek_at(1) == Some('(') {
                    // process substitution
                    let out = c == '>';
                    self.bump();
                    self.bump();
                    let node = self.parse_compound_list(false)?;
                    self.skip_ws_nl();
                    if self.peek() != Some(')') {
                        return if self.at_eof() { self.eof_err("") } else { self.unexpected() };
                    }
                    self.bump();
                    b.part(WordPart::ProcSub(Arc::new(node), out));
                    continue;
                }
                break;
            }
            if c == '~' && self.pos == start && mode == Mode::Normal {
                let mut i = self.pos + 1;
                let mut user = String::new();
                while let Some(&ch) = self.src.get(i) {
                    if ch == '/' || is_meta(ch) {
                        break;
                    }
                    if !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+')) {
                        user.clear();
                        i = usize::MAX;
                        break;
                    }
                    user.push(ch);
                    i += 1;
                }
                if i != usize::MAX {
                    while self.pos < i {
                        self.bump();
                    }
                    b.part(WordPart::Tilde(user));
                    continue;
                }
            }
            if self.read_special(&mut b, mode)? {
                continue;
            }
            b.lit(c);
            self.bump();
        }
        let mut w = b.finish();
        if self.raw_words > 0 {
            if let Some(w) = w.as_mut() {
                let end = self.pos.min(self.src.len());
                let t: String = self.src[start.min(end)..end].iter().collect();
                w.raw = Some(Arc::new(t));
            }
        }
        Ok(w)
    }

    /// An extended pattern group, kept in the word as pattern text (its
    /// expansions and quotes work as anywhere in a word). False, with
    /// nothing read, if it isn't closed.
    fn read_extglob(&mut self, b: &mut WordBuilder) -> PResult<bool> {
        let save = (self.pos, self.line);
        let mut inner = WordBuilder::default();
        inner.lit(self.peek().unwrap_or('@'));
        inner.lit('(');
        self.bump();
        self.bump();
        let mut depth = 1;
        loop {
            let Some(c) = self.peek() else {
                self.pos = save.0;
                self.line = save.1;
                return Ok(false);
            };
            match c {
                ')' => {
                    inner.lit(')');
                    self.bump();
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                '(' => {
                    inner.lit('(');
                    self.bump();
                    depth += 1;
                }
                '\n' => {
                    self.pos = save.0;
                    self.line = save.1;
                    return Ok(false);
                }
                _ => {
                    if !self.read_special(&mut inner, Mode::Normal)? {
                        inner.lit(c);
                        self.bump();
                    }
                }
            }
        }
        if let Some(w) = inner.finish() {
            for p in w.parts {
                b.part(p);
            }
        }
        Ok(true)
    }

    /// Handle quoting/expansion characters. Returns false if `c` is plain.
    fn read_special(&mut self, b: &mut WordBuilder, mode: Mode) -> PResult<bool> {
        let c = match self.peek() {
            Some(c) => c,
            None => return Ok(false),
        };
        match c {
            '\\' => {
                match self.peek_at(1) {
                    Some('\n') => {
                        self.bump();
                        self.bump();
                    }
                    None => {
                        self.bump();
                        if mode == Mode::Heredoc { b.quoted('\\') } else { b.lit('\\') }
                    }
                    Some(n) => {
                        if mode == Mode::Heredoc && !matches!(n, '$' | '`' | '\\') {
                            b.quoted('\\');
                            self.bump();
                        } else {
                            self.bump();
                            self.bump();
                            b.quoted(n);
                        }
                    }
                }
                Ok(true)
            }
            '\'' if mode != Mode::Heredoc => {
                let line = self.line;
                self.bump();
                let mut s = String::new();
                loop {
                    match self.bump() {
                        Some('\'') => break,
                        Some(ch) => s.push(ch),
                        None => return self.eof_quote('\'', line),
                    }
                }
                b.quoted_str(&s);
                Ok(true)
            }
            '"' if mode != Mode::Heredoc => {
                self.bump();
                let parts = self.read_dquote()?;
                b.part(WordPart::DQuoted(parts));
                Ok(true)
            }
            '`' => {
                self.bump();
                let node = self.read_backtick(false)?;
                b.part(WordPart::CmdSub(Arc::new(node)));
                Ok(true)
            }
            '$' => {
                if mode != Mode::Heredoc && self.peek_at(1) == Some('\'') {
                    self.bump();
                    self.bump();
                    let s = self.read_ansi_c()?;
                    b.quoted_str(&s);
                    return Ok(true);
                }
                if mode != Mode::Heredoc && self.peek_at(1) == Some('"') {
                    self.bump();
                    return Ok(true); // $"..." == "..."
                }
                match self.read_dollar()? {
                    Some(p) => {
                        b.part(p);
                        Ok(true)
                    }
                    None => Ok(false),
                }
            }
            _ => Ok(false),
        }
    }

    fn read_dquote(&mut self) -> PResult<Vec<WordPart>> {
        self.dq_depth += 1;
        let r = self.read_dquote_inner();
        self.dq_depth -= 1;
        r
    }

    fn read_dquote_inner(&mut self) -> PResult<Vec<WordPart>> {
        let line = self.line;
        let mut b = WordBuilder::default();
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.eof_quote('"', line),
            };
            match c {
                '"' => {
                    self.bump();
                    break;
                }
                '\\' => {
                    match self.peek_at(1) {
                        Some('\n') => {
                            self.bump();
                            self.bump();
                        }
                        Some(n) if matches!(n, '$' | '`' | '"' | '\\') => {
                            self.bump();
                            self.bump();
                            b.quoted(n);
                        }
                        _ => {
                            self.bump();
                            b.quoted('\\');
                        }
                    }
                }
                '`' => {
                    self.bump();
                    let node = self.read_backtick(true)?;
                    b.part(WordPart::CmdSub(Arc::new(node)));
                }
                '$' => match self.read_dollar()? {
                    Some(p) => b.part(p),
                    None => {
                        self.bump();
                        b.quoted('$');
                    }
                },
                _ => {
                    self.bump();
                    b.quoted(c);
                }
            }
        }
        let mut parts = b.finish().map(|w| w.parts).unwrap_or_default();
        for p in parts.iter_mut() {
            if let WordPart::Lit(s) = p {
                *p = WordPart::Quoted(std::mem::take(s));
            }
        }
        Ok(parts)
    }

    fn read_ansi_c(&mut self) -> PResult<String> {
        let line = self.line;
        let mut s = String::new();
        loop {
            let c = match self.bump() {
                Some(c) => c,
                None => return self.eof_quote('\'', line),
            };
            match c {
                '\'' => break,
                '\\' => {
                    let n = match self.bump() {
                        Some(n) => n,
                        None => return self.eof_err(""),
                    };
                    match n {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        'r' => s.push('\r'),
                        'a' => s.push('\x07'),
                        'b' => s.push('\x08'),
                        'e' | 'E' => s.push('\x1b'),
                        'f' => s.push('\x0c'),
                        'v' => s.push('\x0b'),
                        '\\' => s.push('\\'),
                        '\'' => s.push('\''),
                        '"' => s.push('"'),
                        '?' => s.push('?'),
                        // \x{1F600}
                        'x' if self.peek() == Some('{') => {
                            self.bump();
                            let mut v = 0u32;
                            while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
                                v = v.wrapping_mul(16) + d;
                                self.bump();
                            }
                            if self.peek() == Some('}') {
                                self.bump();
                            }
                            match char::from_u32(v & 0xff) {
                                Some('\0') | None => {
                                    // (A NUL ends it.)
                                    while self.peek().is_some_and(|c| c != '\'') {
                                        self.bump();
                                    }
                                }
                                Some(_) if v & 0x80 != 0 => s.push(qcore::bytes::of_byte(v as u8)),
                                Some(ch) => s.push(ch),
                            }
                        }
                        'x' => {
                            let mut v = 0u32;
                            let mut k = 0;
                            while k < 2 && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                                v = v * 16 + self.bump().unwrap().to_digit(16).unwrap();
                                k += 1;
                            }
                            if k == 0 {
                                s.push_str("\\x");
                            } else if v >= 0x80 {
                                s.push(qcore::bytes::of_byte(v as u8));
                            } else if let Some(ch) = char::from_u32(v) {
                                s.push(ch);
                            }
                        }
                        'u' | 'U' => {
                            let max = if n == 'u' { 4 } else { 8 };
                            let mut v = 0u32;
                            let mut k = 0;
                            while k < max && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                                v = v * 16 + self.bump().unwrap().to_digit(16).unwrap();
                                k += 1;
                            }
                            if k == 0 {
                                s.push('\\');
                                s.push(n);
                            } else if let Some(ch) = char::from_u32(v) {
                                s.push(ch);
                            }
                        }
                        'c' if self.peek() == Some('\'') => s.push_str("\\c"),
                        'c' => {
                            // (\c? is DEL; \c\\ takes both backslashes.)
                            if self.peek() == Some('?') {
                                self.bump();
                                s.push('\x7f');
                            } else if let Some(x) = self.bump() {
                                if x == '\\' && self.peek() == Some('\\') {
                                    self.bump();
                                }
                                s.push(char::from_u32((x as u32) & 0x1f).unwrap_or(x));
                            }
                        }
                        '0'..='7' => {
                            let mut v = n.to_digit(8).unwrap();
                            let mut k = 1;
                            while k < 3 && self.peek().is_some_and(|c| ('0'..='7').contains(&c)) {
                                v = v * 8 + self.bump().unwrap().to_digit(8).unwrap();
                                k += 1;
                            }
                            let b = (v & 0xff) as u8;
                            s.push(if b >= 0x80 { qcore::bytes::of_byte(b) } else { b as char });
                        }
                        other => {
                            s.push('\\');
                            s.push(other);
                        }
                    }
                }
                c => s.push(c),
            }
        }
        // bash: a NUL ends the string ($'a\0b' is "a").
        if let Some(i) = s.find('\0') {
            s.truncate(i);
        }
        // ($'\xc3\xa9' is an é.)
        Ok(qcore::bytes::joined(s))
    }

    fn read_backtick(&mut self, in_dq: bool) -> PResult<Node> {
        let line = self.line;
        let mut inner = String::new();
        loop {
            let c = match self.bump() {
                Some(c) => c,
                None => return self.eof_quote('`', line),
            };
            match c {
                '`' => break,
                '\\' => match self.peek() {
                    Some(n) if n == '$' || n == '`' || n == '\\' || (in_dq && n == '"') => {
                        inner.push(n);
                        self.bump();
                    }
                    Some('\n') => {
                        self.bump();
                    }
                    _ => inner.push('\\'),
                },
                c => inner.push(c),
            }
        }
        let mut sub = Parser::new(&inner, line);
        sub.aliases = self.aliases.clone();
        // (bash reads what is between them when it runs it: that is when an error is one.)
        Ok(sub.parse_program().unwrap_or_else(|e| Node::Bad { msg: e.msg, line: e.line, text: inner.lines().nth(e.line.saturating_sub(line) as usize).filter(|_| !e.incomplete).map(str::to_string) }))
    }

    /// Parse `$...` at the current position. Returns None if `$` is literal.
    fn read_dollar(&mut self) -> PResult<Option<WordPart>> {
        // $\<newline>name: the line continuation goes first.
        while self.peek_at(1) == Some('\\') && self.peek_at(2) == Some('\n') {
            let at = self.pos + 1;
            self.src.drain(at..at + 2);
            let adj = |p: usize| if p >= at + 2 { p - 2 } else { p };
            for g in self.alias_guard.iter_mut() {
                g.1 = adj(g.1);
            }
            self.heredoc_nl = self.heredoc_nl.map(adj);
            self.heredoc_resume = self.heredoc_resume.map(adj);
            self.alias_next = self.alias_next.map(adj);
            self.line += 1;
        }
        let n = match self.peek_at(1) {
            Some(n) => n,
            None => return Ok(None),
        };
        match n {
            '[' => {
                // $[expr], the old form of $((expr)).
                let mut depth = 0i32;
                let mut i = self.pos + 2;
                while let Some(&c) = self.src.get(i) {
                    match c {
                        '[' => depth += 1,
                        ']' if depth == 0 => break,
                        ']' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                if i >= self.src.len() {
                    return Ok(None);
                }
                let line = self.line;
                let text: String = self.src[self.pos + 2..i].iter().collect();
                while self.pos <= i {
                    self.bump();
                }
                Ok(Some(WordPart::Arith(Parser::parse_arith_word(&text, line)?)))
            }
            '(' => {
                if self.peek_at(2) == Some('(') {
                    if let Some(end) = self.find_arith_end(self.pos + 3) {
                        let line = self.line;
                        let text: String = self.src[self.pos + 3..end].iter().collect();
                        while self.pos < end + 2 {
                            self.bump();
                        }
                        return Ok(Some(WordPart::Arith(Parser::parse_arith_word(&text, line)?)));
                    }
                }
                let first = (self.line, self.peek_at(2) == Some('('));
                self.bump();
                self.bump();
                self.comsubs += 1;
                // (The quotes around it are not around what is in it.)
                let quoted = std::mem::take(&mut self.dq_depth);
                let blanks = self.subscript_blanks.take();
                let node = self.parse_compound_list(true);
                (self.dq_depth, self.subscript_blanks) = (quoted, blanks);
                self.comsubs -= 1;
                let eof = if first.1 { first.0 } else { self.line + (self.src.last() != Some(&'\n')) as u32 };
                let node = match node {
                    // (Whatever else is open in it.)
                    Err(e) if e.incomplete && e.msg.starts_with("syntax error") => return self.eof_quote(')', eof),
                    n => n?,
                };
                self.skip_ws_nl();
                if self.peek() != Some(')') {
                    return if self.at_eof() { self.eof_quote(')', eof) } else { self.unexpected() };
                }
                self.bump();
                Ok(Some(WordPart::CmdSub(Arc::new(node))))
            }
            '{' => {
                let start = (self.pos, self.line);
                self.bump();
                self.bump();
                match self.read_braced_param() {
                    Ok(p) => Ok(Some(WordPart::Param(Box::new(p)))),
                    Err(e) if e.msg == "bad substitution" && !e.incomplete => {
                        // Keep the text up to the matching brace.
                        self.pos = start.0 + 2;
                        self.line = start.1;
                        let mut depth = 1;
                        while let Some(c) = self.peek() {
                            self.bump();
                            match c {
                                '{' => depth += 1,
                                '}' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if depth != 0 {
                            return self.eof_quote('}', start.1);
                        }
                        let text: String = self.src[start.0..self.pos].iter().collect();
                        // (bash has made '...' of each $'...' by then.)
                        let text = if self.here { text } else { text.replace("$'", "'") };
                        Ok(Some(WordPart::BadSubst(text)))
                    }
                    Err(e) if e.incomplete && e.msg.ends_with("`}'") => self.eof_quote('}', start.1),
                    Err(e) => Err(e),
                }
            }
            c if is_name_start(c) => {
                self.bump();
                let name = self.read_name().unwrap();
                if self.peek() == Some('{') && self.dq_depth == 0 {
                    return Ok(Some(WordPart::Bare(name)));
                }
                Ok(Some(WordPart::Param(Box::new(ParamExp { name, index: None, indirect: false, braces: false, op: ParamOp::Plain }))))
            }
            c if c.is_ascii_digit() || matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!') => {
                self.bump();
                self.bump();
                Ok(Some(WordPart::Param(Box::new(ParamExp { name: c.to_string(), index: None, indirect: false, braces: false, op: ParamOp::Plain }))))
            }
            _ => Ok(None),
        }
    }

    fn read_braced_param(&mut self) -> PResult<ParamExp> {
        let mut length = false;
        let mut indirect = false;
        self.skip_joins();
        // In double quotes `$'...'` stands for its text here: "${$'x1'%y}" is "${x1%y}".
        if self.dq_depth > 0 && !self.here && self.starts_with("$'") {
            let start = self.pos;
            self.bump();
            self.bump();
            let text: Vec<char> = self.read_ansi_c()?.chars().collect();
            if self.alias_guard.is_empty() && self.heredoc_resume.is_none() {
                self.src.splice(start..self.pos, text);
                self.pos = start;
            }
        }
        if self.peek() == Some('#') {
            let n = self.peek_at(1);
            let transform = n == Some('@') && self.peek_at(2).is_some_and(|c| TRANSFORMS.contains(c)) && self.peek_at(3) == Some('}');
            // (${#-x}, ${##x}, ${#@Q}: operators on $#.)
            if n.is_some_and(|c| is_name_start(c) || c.is_ascii_digit() || matches!(c, '@' | '*' | '?' | '-' | '$' | '!' | '#'))
                && !(matches!(n, Some('-') | Some('?') | Some('#')) && self.peek_at(2) != Some('}'))
                && !transform
            {
                length = true;
                self.bump();
            } else if n.is_some_and(|c| c != '}') && matches!(n, Some(':' | '/' | '%' | '=' | '+')) && self.peek_at(2) == Some('}') {
                return self.err("bad substitution");
            }
        } else if self.peek() == Some('!') && self.peek_at(1).is_some_and(|c| is_name_start(c) || c.is_ascii_digit() || c == '@' || c == '*' || c == '#') {
            indirect = true;
            self.bump();
        }
        let name = match self.peek() {
            Some(c) if is_name_start(c) => self.read_name().unwrap(),
            Some(c) if c.is_ascii_digit() => {
                let mut s = String::new();
                while let Some(d) = self.peek() {
                    if d.is_ascii_digit() {
                        s.push(d);
                        self.bump();
                    } else {
                        break;
                    }
                }
                s
            }
            Some(c) if matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!') => {
                self.bump();
                c.to_string()
            }
            _ => return self.err("bad substitution"),
        };
        self.skip_joins();
        let mut index = None;
        if self.peek() == Some('[') {
            self.bump();
            let w = self.read_until(&[']'])?;
            if self.peek() != Some(']') {
                return self.err("bad substitution");
            }
            self.bump();
            index = Some(w);
        }
        let mut p = ParamExp { name, index, indirect, braces: true, op: ParamOp::Plain };
        if length {
            p.op = ParamOp::Length;
            if self.peek() != Some('}') {
                return self.err("bad substitution");
            }
            self.bump();
            return Ok(p);
        }
        if indirect && (self.starts_with("*}") || self.starts_with("@}")) {
            // ${!prefix*}
            let c = self.bump().unwrap();
            self.bump();
            p.name.push(c);
            return Ok(p);
        }
        let c = match self.peek() {
            Some(c) => c,
            None => return self.eof_quote('}', self.line),
        };
        p.op = match c {
            '}' => {
                self.bump();
                return Ok(p);
            }
            ':' => {
                self.bump();
                match self.peek() {
                    Some('}') => return self.err("bad substitution"),
                    Some('-') => {
                        self.bump();
                        ParamOp::Default(true, self.read_value_word()?)
                    }
                    Some('=') => {
                        self.bump();
                        ParamOp::Assign(true, self.read_value_word()?)
                    }
                    Some('?') => {
                        self.bump();
                        ParamOp::Error(true, self.read_value_word()?)
                    }
                    Some('+') => {
                        self.bump();
                        ParamOp::Alt(true, self.read_value_word()?)
                    }
                    _ => {
                        let off = self.read_until(&[':', '}'])?;
                        let len = if self.peek() == Some(':') {
                            self.bump();
                            Some(self.read_until(&['}'])?)
                        } else {
                            None
                        };
                        ParamOp::Substr(off, len)
                    }
                }
            }
            '-' => {
                self.bump();
                ParamOp::Default(false, self.read_value_word()?)
            }
            '=' => {
                self.bump();
                ParamOp::Assign(false, self.read_value_word()?)
            }
            '?' => {
                self.bump();
                ParamOp::Error(false, self.read_value_word()?)
            }
            '+' => {
                self.bump();
                ParamOp::Alt(false, self.read_value_word()?)
            }
            '#' => {
                self.bump();
                let long = self.peek() == Some('#');
                if long {
                    self.bump();
                }
                ParamOp::TrimPrefix(long, self.read_until(&['}'])?)
            }
            '%' => {
                self.bump();
                let long = self.peek() == Some('%');
                if long {
                    self.bump();
                }
                ParamOp::TrimSuffix(long, self.read_until(&['}'])?)
            }
            '/' => {
                self.bump();
                let (all, anchor) = match self.peek() {
                    Some('/') => {
                        self.bump();
                        (true, 0)
                    }
                    Some('#') => {
                        self.bump();
                        (false, 1)
                    }
                    Some('%') => {
                        self.bump();
                        (false, 2)
                    }
                    _ => (false, 0),
                };
                // bash: a / right after the operator belongs to the pattern
                // (${x////c} replaces every / with c).
                let lead = anchor == 0 && self.peek() == Some('/');
                if lead {
                    self.bump();
                }
                let mut pat = self.read_until(&['/', '}'])?;
                if lead {
                    pat.parts.insert(0, WordPart::Lit("/".into()));
                }
                let rep = if self.peek() == Some('/') {
                    self.bump();
                    Some(self.read_until(&['}'])?)
                } else {
                    None
                };
                ParamOp::Replace(all, anchor, pat, rep)
            }
            '^' | ',' | '~' => {
                self.bump();
                let all = self.peek() == Some(c);
                if all {
                    self.bump();
                }
                ParamOp::Case(c, all, self.read_until(&['}'])?)
            }
            '@' => {
                self.bump();
                match self.peek() {
                    Some(t) if t != '}' => {
                        self.bump();
                        ParamOp::Transform(t)
                    }
                    _ => return self.err("bad substitution"),
                }
            }
            _ => return self.err("bad substitution"),
        };
        if self.peek() != Some('}') {
            return if self.at_eof() { self.eof_quote('}', self.line) } else { self.err("bad substitution") };
        }
        self.bump();
        Ok(p)
    }

    /// Read an embedded word until one of `stops` (unquoted, not nested).
    /// The word of ${v-word}, ${v=word}, ${v?word}, ${v+word}: inside
    /// "..." it follows double-quote rules (' is literal, \ escapes only
    /// $ ` " \ } and newline), as in bash.
    fn read_value_word(&mut self) -> PResult<Word> {
        if self.dq_depth == 0 {
            return self.read_until(&['}']);
        }
        let mut b = WordBuilder::default();
        // Between literal quotes a `}` doesn't end the word (in POSIX mode
        // they are just characters); the rest works as outside them.
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.eof_quote('}', self.line),
            };
            // The first unquoted `}` ends the word; bare braces don't nest.
            if c == '}' {
                break;
            }
            if c == '\'' && self.posix {
                self.bump();
                b.quoted(c);
                continue;
            }
            if c == '$' && self.here && self.peek_at(1) == Some('\'') {
                self.bump();
                b.quoted(c);
                continue;
            }
            if c == '\'' {
                let line = self.line;
                self.bump();
                let Some(len) = self.src[self.pos..].iter().position(|&c| c == '\'') else { return self.eof_quote('\'', line) };
                let text: String = self.src[self.pos..self.pos + len].iter().collect();
                for _ in 0..=len {
                    self.bump();
                }
                b.quoted('\'');
                // (Half an expansion in it is just text.)
                for p in self.expanded_text(&text, line, true).unwrap_or_else(|_| vec![WordPart::Quoted(text)]) {
                    b.part(p);
                }
                b.quoted('\'');
                continue;
            }
            if c == '\\' {
                match self.peek_at(1) {
                    Some('\n') => {
                        self.bump();
                        self.bump();
                    }
                    Some(n) if matches!(n, '$' | '`' | '"' | '\\' | '}') => {
                        self.bump();
                        self.bump();
                        b.quoted(n);
                    }
                    _ => {
                        self.bump();
                        b.quoted('\\');
                        // (`\'` starts no quotes.)
                        if self.peek() == Some('\'') {
                            self.bump();
                            b.quoted('\'');
                        }
                    }
                }
                continue;
            }
            if c == '"' {
                // In a nested "..." a backslash quotes any character.
                let line = self.line;
                self.bump();
                loop {
                    match self.peek() {
                        None => return self.eof_quote('"', line),
                        Some('"') => {
                            self.bump();
                            break;
                        }
                        Some('\\') => {
                            self.bump();
                            if let Some(c) = self.bump().filter(|&c| c != '\n') {
                                b.quoted(c);
                            }
                        }
                        Some(c) => {
                            if c == '\'' || !self.read_special(&mut b, Mode::Embedded)? {
                                b.quoted(c);
                                self.bump();
                            }
                        }
                    }
                }
                continue;
            }
            if self.read_special(&mut b, Mode::Embedded)? {
                continue;
            }
            b.quoted(c);
            self.bump();
        }
        Ok(b.finish().unwrap_or_default())
    }

    fn read_until(&mut self, stops: &[char]) -> PResult<Word> {
        let here = std::mem::take(&mut self.here);
        let r = self.read_until_inner(stops);
        self.here = here;
        r
    }

    fn read_until_inner(&mut self, stops: &[char]) -> PResult<Word> {
        let mut b = WordBuilder::default();
        // bash: the first unquoted `}` ends ${...}; bare braces in the word
        // don't nest (${x-a{b}c} is "a{b" then "c}").
        let mut brackets = 0i32;
        // The offset of ${v:offset:length}: a `?` has its own `:`.
        let (offset, mut choices) = (stops.contains(&':'), 0);
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.eof_quote('}', self.line),
            };
            if c == ':' && choices > 0 {
                choices -= 1;
                b.lit(c);
                self.bump();
                continue;
            }
            if brackets == 0 && stops.contains(&c) {
                break;
            }
            choices += (offset && c == '?') as i32;
            if c == '[' && stops.contains(&']') {
                // ${a[a[0]]}: nested subscripts.
                brackets += 1;
            } else if c == ']' && brackets > 0 {
                brackets -= 1;
            }
            if c == '~' && b.is_empty() {
                // tilde at start of operator word
                let mut i = self.pos + 1;
                let mut user = String::new();
                while let Some(&ch) = self.src.get(i) {
                    if ch == '/' || stops.contains(&ch) || !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')) {
                        break;
                    }
                    user.push(ch);
                    i += 1;
                }
                if self.src.get(i).is_none_or(|&ch| ch == '/' || stops.contains(&ch)) {
                    while self.pos < i {
                        self.bump();
                    }
                    b.part(WordPart::Tilde(user));
                    continue;
                }
            }
            if self.read_special(&mut b, Mode::Embedded)? {
                continue;
            }
            b.lit(c);
            self.bump();
        }
        Ok(b.finish().unwrap_or_default())
    }

    /// Find the index of the `))` closing an arithmetic expression whose
    /// text starts at `from`. Returns None if this is not arithmetic.
    fn find_arith_end(&self, from: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut i = from;
        let mut quote: Option<char> = None;
        while i < self.src.len() {
            let c = self.src[i];
            if let Some(q) = quote {
                if c == '\\' && q == '"' {
                    i += 2;
                    continue;
                }
                if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match c {
                '\'' | '"' => quote = Some(c),
                '\\' => {
                    i += 2;
                    continue;
                }
                '(' => depth += 1,
                ')' => {
                    if depth == 0 {
                        return if self.src.get(i + 1) == Some(&')') { Some(i) } else { None };
                    }
                    depth -= 1;
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// Parse arithmetic text into a word: `$` expansions and quotes are
    /// processed; everything else is literal.
    /// A word that is a number to its command (`[[ a[$k] -gt 1 ]]`,
    /// `${s:a[$k]}`): subscripts as in `$((...))`.
    pub fn arith_word(w: &Word) -> std::borrow::Cow<'_, Word> {
        if !w.parts.iter().any(|p| matches!(p, WordPart::Lit(s) if s.contains('['))) {
            return std::borrow::Cow::Borrowed(w);
        }
        let mut b = WordBuilder::default();
        let mut open: Vec<(String, WordBuilder)> = Vec::new();
        for p in &w.parts {
            let WordPart::Lit(s) = p else {
                b.part(p.clone());
                continue;
            };
            for c in s.chars() {
                if c == '[' {
                    open.push((b.last_name().to_string(), std::mem::take(&mut b)));
                } else if let (']', Some((name, before))) = (c, if c == ']' { open.pop() } else { None }) {
                    let inside = std::mem::replace(&mut b, before);
                    b.index(name, inside, true);
                } else {
                    b.lit(c);
                }
            }
        }
        while let Some((_, before)) = open.pop() {
            let inside = std::mem::replace(&mut b, before);
            b.index(String::new(), inside, false);
        }
        std::borrow::Cow::Owned(b.finish().unwrap_or_default())
    }

    pub fn parse_arith_word(text: &str, line: u32) -> PResult<Word> {
        Parser::arith_text(text, line, false)
    }

    /// What is between the brackets of `a[...]`, where a key may be in quotes.
    pub fn parse_subscript(text: &str, line: u32) -> PResult<Word> {
        Parser::arith_text(text, line, true)
    }

    fn arith_text(text: &str, line: u32, key: bool) -> PResult<Word> {
        let mut sub = Parser::new(text, line);
        let mut b = WordBuilder::default();
        // `name[`, each with what comes before it.
        let mut open: Vec<(String, WordBuilder)> = Vec::new();
        while !sub.at_eof() {
            let c = sub.peek().unwrap();
            if c == '\'' && open.is_empty() && !key {
                // (Only a key may be in quotes: a['x y'].)
                b.lit(c);
                sub.bump();
                continue;
            }
            if c == '\'' {
                sub.bump();
                while let Some(ch) = sub.bump() {
                    if ch == '\'' {
                        break;
                    }
                    b.quoted(ch);
                }
                continue;
            }
            if sub.read_special(&mut b, Mode::Arith)? {
                continue;
            }
            sub.bump();
            if c == '[' {
                open.push((b.last_name().to_string(), std::mem::take(&mut b)));
            } else if let (']', Some((name, before))) = (c, if c == ']' { open.pop() } else { None }) {
                let inside = std::mem::replace(&mut b, before);
                b.index(name, inside, true);
            } else {
                b.lit(c);
            }
        }
        while let Some((_, before)) = open.pop() {
            let inside = std::mem::replace(&mut b, before);
            b.index(String::new(), inside, false);
        }
        Ok(b.finish().unwrap_or_default())
    }
}

/// Split `init; cond; step` of an arithmetic for (respecting parens).
fn split_arith_for(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ';' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// In assignment values, `~` after `=` (start) or `:` expands.
/// The value of `$'...'` text (what is between the quotes).
pub fn decode_ansi_c(inner: &str) -> String {
    let mut p = Parser::new(&format!("{inner}'"), 1);
    p.read_ansi_c().unwrap_or_default()
}

fn tilde_in_assign_arg(w: Word) -> Word {
    // Nearly every word has no `~`: that is checked first (memchr).
    let split = match w.parts.first() {
        Some(WordPart::Lit(s)) if s.contains('~') => s.find('=').filter(|&i| i > 0 && is_name(&s[..i])),
        _ => None,
    };
    let Some(eq) = split else { return w };
    let mut parts = w.parts;
    let WordPart::Lit(first) = parts.remove(0) else { return Word { parts, raw: None } };
    let (head, rest) = first.split_at(eq + 1);
    let mut tail = vec![WordPart::Lit(rest.to_string())];
    tail.extend(parts);
    let mut out = vec![WordPart::Lit(head.to_string())];
    out.extend(tilde_in_assignment(tail.into_iter().filter(|p| !matches!(p, WordPart::Lit(s) if s.is_empty())).collect()));
    Word { raw: None, parts: out }
}

fn tilde_in_assignment(parts: Vec<WordPart>) -> Vec<WordPart> {
    let mut out = Vec::new();
    for (pi, p) in parts.into_iter().enumerate() {
        match p {
            WordPart::Lit(s) if s.contains('~') => {
                let mut cur = String::new();
                let chars: Vec<char> = s.chars().collect();
                let mut i = 0;
                while i < chars.len() {
                    let c = chars[i];
                    let at_start = (pi == 0 && i == 0 && cur.is_empty() && out.is_empty()) || (i > 0 && chars[i - 1] == ':');
                    if c == '~' && at_start {
                        let mut j = i + 1;
                        let mut user = String::new();
                        while j < chars.len() && chars[j] != '/' && chars[j] != ':' {
                            user.push(chars[j]);
                            j += 1;
                        }
                        if user.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')) {
                            if !cur.is_empty() {
                                out.push(WordPart::Lit(std::mem::take(&mut cur)));
                            }
                            out.push(WordPart::Tilde(user));
                            i = j;
                            continue;
                        }
                    }
                    cur.push(c);
                    i += 1;
                }
                if !cur.is_empty() {
                    out.push(WordPart::Lit(cur));
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Encode a declaration-builtin assignment back into a word the builtin
/// will re-parse at run time.
fn assign_to_word(a: Assign) -> Word {
    let raw = a.raw.clone();
    let mut parts = Vec::new();
    let mut head = a.name.clone();
    if a.index.is_some() {
        // NAME[ index ]=
        parts.push(WordPart::Lit(format!("{head}[")));
        parts.extend(a.index.clone().unwrap().parts);
        parts.push(WordPart::Lit(format!("]{}=", if a.append { "+" } else { "" })));
    } else {
        head.push_str(if a.append { "+=" } else { "=" });
        parts.push(WordPart::Lit(head));
    }
    match a.value {
        AssignValue::Scalar(w) => {
            if !w.parts.is_empty() {
                parts.push(WordPart::Value(w));
            }
        }
        AssignValue::Array(elems) => parts.push(WordPart::ArrayLit(elems)),
    }
    Word { parts, raw }
}

/// Accumulates word parts, merging adjacent literals.
#[derive(Default)]
struct WordBuilder {
    parts: Vec<WordPart>,
    lit: String,
    quoted: String,
    any: bool,
}

impl WordBuilder {
    fn flush_lit(&mut self) {
        if !self.lit.is_empty() {
            self.parts.push(WordPart::Lit(std::mem::take(&mut self.lit)));
        }
    }
    fn flush_quoted(&mut self) {
        if !self.quoted.is_empty() {
            self.parts.push(WordPart::Quoted(std::mem::take(&mut self.quoted)));
        }
    }
    fn lit(&mut self, c: char) {
        self.flush_quoted();
        self.lit.push(c);
        self.any = true;
    }
    fn quoted(&mut self, c: char) {
        self.flush_lit();
        self.quoted.push(c);
        self.any = true;
    }
    fn quoted_str(&mut self, s: &str) {
        self.flush_lit();
        if s.is_empty() {
            self.flush_quoted();
            self.parts.push(WordPart::Quoted(String::new()));
        } else {
            self.quoted.push_str(s);
        }
        self.any = true;
    }
    fn part(&mut self, p: WordPart) {
        self.flush_lit();
        self.flush_quoted();
        self.parts.push(p);
        self.any = true;
    }
    /// The variable name that the literal text ends with.
    fn last_name(&self) -> &str {
        let at = self.lit.rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_').map_or(0, |i| i + 1);
        let name = &self.lit[at..];
        if name.starts_with(|c: char| c.is_ascii_digit()) { "" } else { name }
    }
    /// `[inside]` after `name` in arithmetic. Without anything to expand, or
    /// a name, it is text like the rest.
    fn index(&mut self, name: String, inside: WordBuilder, closed: bool) {
        if closed && !name.is_empty() && !(inside.parts.is_empty() && inside.quoted.is_empty()) {
            self.part(WordPart::ArithIndex(name, inside.finish().unwrap_or_default()));
            return;
        }
        self.lit('[');
        for p in inside.finish().unwrap_or_default().parts {
            match p {
                WordPart::Lit(s) => s.chars().for_each(|c| self.lit(c)),
                p => self.part(p),
            }
        }
        if closed {
            self.lit(']');
        }
    }
    fn is_empty(&self) -> bool {
        !self.any
    }
    fn finish(mut self) -> Option<Word> {
        self.flush_lit();
        self.flush_quoted();
        if !self.any {
            return None;
        }
        Some(Word { raw: None, parts: self.parts })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Node {
        Parser::new(s, 1).parse_program().unwrap_or_else(|e| panic!("{s:?}: {}", e.msg))
    }

    #[test]
    fn basics() {
        parse("echo hi");
        parse("a=1 b=2 cmd x y >out 2>&1 <in");
        parse("if true; then echo a; elif false; then echo b; else echo c; fi");
        parse("for i in 1 2 3; do echo $i; done");
        parse("for i\ndo echo $i\ndone");
        parse("while read x; do :; done < f");
        parse("case $x in a|b) echo ab;; *) echo other;; esac");
        parse("case $x in (a) echo;; esac");
        parse("f() { echo $1; }; f x");
        parse("function g { echo; }");
        parse("x=$(echo $(echo hi))");
        parse("echo `echo \\`date\\``");
        parse("echo ${x:-a b} ${#y} ${z%%.*} ${w/a/b} ${v:1:2}");
        parse("echo $((1 + 2 * (3 - 1)))");
        parse("(( i++ ))");
        parse("for ((i=0; i<3; i++)); do echo $i; done");
        parse("[[ -f x && $a == b* || $c =~ ^(a|b)$ ]]");
        parse("cat <<EOF\nhello $x\nEOF\necho after");
        parse("cat <<'EOF' | wc\n$x\nEOF");
        parse("a=(1 2 3); echo ${a[@]}");
        parse("echo a && echo b || echo c &");
        parse("! true | false");
        parse("x=$(case a in a) echo yes;; esac)");
        parse("echo $'a\\tb'");
        parse("diff <(ls) <(ls -a)");
        parse("local -a arr=(x y)");
        parse("echo hi # comment\n# full comment\necho there");
        parse("{ echo a; echo b; } > f");
        parse("echo a\\\nb");
    }

    #[test]
    fn incomplete() {
        for s in ["if true; then", "echo 'abc", "for i in a; do", "echo $(", "a &&", "cat <<EOF\nx"] {
            let mut p = Parser::new(s, 1);
            p.interactive = true;
            let e = p.parse_program().unwrap_err();
            assert!(e.incomplete, "{s:?} should be incomplete: {}", e.msg);
        }
        let e = Parser::new("if fi", 1).parse_program().unwrap_err();
        assert!(!e.incomplete);
    }

    #[test]
    fn heredoc_multi() {
        let n = parse("cat <<A <<B\na\nA\nb\nB\necho x");
        if let Node::List(items) = n {
            assert_eq!(items.len(), 2);
        } else {
            panic!();
        }
    }
}

/// `[key]=value` / `[key]+=value` in an array literal: the key is
/// everything between the leading `[` and the `]=` in an unquoted part.
fn split_keyed_elem(w: &Word) -> Option<ArrayElem> {
    let WordPart::Lit(first) = w.parts.first()? else { return None };
    if !first.starts_with('[') {
        return None;
    }
    let mut key: Vec<WordPart> = Vec::new();
    for (pi, p) in w.parts.iter().enumerate() {
        let WordPart::Lit(s) = p else {
            if pi == 0 {
                return None;
            }
            key.push(p.clone());
            continue;
        };
        let text = if pi == 0 { &s[1..] } else { &s[..] };
        let found = text.find("]=").map(|i| (i, i + 2, false)).into_iter().chain(text.find("]+=").map(|i| (i, i + 3, true))).min_by_key(|x| x.0);
        match found {
            Some((close, after, append)) => {
                if close > 0 {
                    key.push(WordPart::Lit(text[..close].to_string()));
                }
                let mut vparts = Vec::new();
                if after < text.len() {
                    vparts.push(WordPart::Lit(text[after..].to_string()));
                }
                vparts.extend(w.parts[pi + 1..].iter().cloned());
                return Some(ArrayElem { key: Some(Word { raw: None, parts: key }), value: Word { raw: None, parts: tilde_in_assignment(vparts) }, append });
            }
            None => {
                if !text.is_empty() {
                    key.push(WordPart::Lit(text.to_string()));
                }
            }
        }
    }
    None
}
