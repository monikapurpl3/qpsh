//! Recursive-descent parser producing a slot-resolved tree, plus static
//! scalar/array inference for variables and function parameters.

use crate::ast::*;
use crate::lexer::{Tok, Token, lex};
use crate::regex::Re;
use crate::util::StackGuard;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Unknown,
    Scalar,
    Array,
}

struct FnInfo {
    name: String,
    params: Vec<String>,
    kinds: Vec<Kind>,
    body: Option<Vec<Stmt>>,
    first_line: u32,
}

struct Link {
    callee: u32,
    pos: usize,
    ctx: Option<u32>,
    var: VarRef,
    line: u32,
}

type PR<T> = Result<T, String>;

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    gmap: HashMap<String, u32>,
    gnames: Vec<String>,
    gkind: Vec<Kind>,
    fmap: HashMap<String, u32>,
    funcs: Vec<FnInfo>,
    cur: Option<u32>,
    links: Vec<Link>,
    calls: Vec<(u32, usize, u32)>,
    regexes: Vec<(Vec<u8>, Rc<Re>)>,
    no_gt: bool,
    loops: usize,
    nranges: usize,
    uses_rt: bool,
    uses_procinfo: bool,
    wants_cr: bool,
    guard: StackGuard,
    begin: Vec<Vec<Stmt>>,
    end: Vec<Vec<Stmt>>,
    beginfile: Vec<Vec<Stmt>>,
    endfile: Vec<Vec<Stmt>>,
    rules: Vec<Rule>,
    chain: usize,
}

pub fn parse(src: &[u8]) -> Result<Program, String> {
    let toks = lex(src).map_err(|(l, m)| format!("line {l}: {m}"))?;
    let mut p = Parser {
        toks,
        pos: 0,
        gmap: HashMap::new(),
        gnames: Vec::new(),
        gkind: Vec::new(),
        fmap: HashMap::new(),
        funcs: Vec::new(),
        cur: None,
        links: Vec::new(),
        calls: Vec::new(),
        regexes: Vec::new(),
        no_gt: false,
        loops: 0,
        nranges: 0,
        uses_rt: false,
        uses_procinfo: false,
        wants_cr: false,
        guard: StackGuard::new(),
        begin: Vec::new(),
        end: Vec::new(),
        beginfile: Vec::new(),
        endfile: Vec::new(),
        rules: Vec::new(),
        chain: 0,
    };
    for (i, n) in SPECIAL_NAMES.iter().enumerate() {
        p.gmap.insert(n.to_string(), i as u32);
        p.gnames.push(n.to_string());
        p.gkind.push(if special_is_array(i as u32) { Kind::Array } else { Kind::Scalar });
    }
    p.program()?;
    p.finish()
}

fn is_lvalue(e: &Expr) -> bool {
    matches!(e, Expr::Var(_) | Expr::Local(_) | Expr::NF | Expr::Field(_) | Expr::Index(..))
}

fn to_lval(e: Expr) -> Result<LVal, Expr> {
    Ok(match e {
        Expr::Var(s) if s < NSPECIAL => LVal::Special(s),
        Expr::Var(s) => LVal::Var(s),
        Expr::Local(s) => LVal::Local(s),
        Expr::NF => LVal::Special(NF),
        Expr::Field(i) => LVal::Field(*i),
        Expr::Index(a, s) => LVal::Index(a, s),
        other => return Err(other),
    })
}

fn tok_desc(t: &Tok) -> String {
    match t {
        Tok::Newline => "newline".into(),
        Tok::Eof => "end of program".into(),
        Tok::Number(n) => format!("{n}"),
        Tok::Str(s) => format!("\"{}\"", String::from_utf8_lossy(s)),
        Tok::Regex(s) => format!("/{}/", String::from_utf8_lossy(s)),
        Tok::Name(s) | Tok::FuncName(s) => s.clone(),
        Tok::Builtin(b) => format!("{b:?}").to_lowercase(),
        t => {
            let s = match t {
                Tok::LBrace => "{",
                Tok::RBrace => "}",
                Tok::LParen => "(",
                Tok::RParen => ")",
                Tok::LBracket => "[",
                Tok::RBracket => "]",
                Tok::Semi => ";",
                Tok::Comma => ",",
                Tok::Plus => "+",
                Tok::Minus => "-",
                Tok::Star => "*",
                Tok::Slash => "/",
                Tok::Percent => "%",
                Tok::Pow => "^",
                Tok::Not => "!",
                Tok::Gt => ">",
                Tok::Lt => "<",
                Tok::Ge => ">=",
                Tok::Le => "<=",
                Tok::Eq => "==",
                Tok::Ne => "!=",
                Tok::Pipe => "|",
                Tok::PipeAmp => "|&",
                Tok::Question => "?",
                Tok::Colon => ":",
                Tok::Match => "~",
                Tok::NoMatch => "!~",
                Tok::Dollar => "$",
                Tok::Assign => "=",
                Tok::And => "&&",
                Tok::Or => "||",
                Tok::Incr => "++",
                Tok::Decr => "--",
                Tok::Append => ">>",
                _ => return format!("{t:?}").to_lowercase(),
            };
            s.into()
        }
    }
}

impl Parser {
    #[inline]
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_at(&self, k: usize) -> &Tok {
        let i = (self.pos + k).min(self.toks.len() - 1);
        &self.toks[i].tok
    }
    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }
    fn advance(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.advance();
            true
        } else {
            false
        }
    }
    fn err<T>(&self, msg: &str) -> PR<T> {
        Err(format!("line {}: {}", self.line(), msg))
    }
    fn syntax<T>(&self) -> PR<T> {
        Err(format!("line {}: syntax error at or near {}", self.line(), tok_desc(self.peek())))
    }
    fn expect(&mut self, t: Tok) -> PR<()> {
        if self.eat(&t) { Ok(()) } else { self.syntax() }
    }
    fn opt_nl(&mut self) {
        while *self.peek() == Tok::Newline {
            self.advance();
        }
    }
    fn is_term(&self) -> bool {
        matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::RBrace | Tok::Eof)
    }
    fn chain_step(&mut self) -> PR<()> {
        self.chain += 1;
        if self.chain > 3000 {
            return self.err("expression too complex");
        }
        Ok(())
    }

    fn depth(&self) -> PR<()> {
        if self.guard.ok() { Ok(()) } else { self.err("program nested too deeply") }
    }

    // ---- symbols ----

    fn func_id(&mut self, name: &str) -> u32 {
        if let Some(&i) = self.fmap.get(name) {
            return i;
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(FnInfo { name: name.to_string(), params: Vec::new(), kinds: Vec::new(), body: None, first_line: self.line() });
        self.fmap.insert(name.to_string(), i);
        i
    }

    fn var_ref(&mut self, name: &str) -> VarRef {
        if let Some(f) = self.cur {
            if let Some(i) = self.funcs[f as usize].params.iter().position(|p| p == name) {
                return VarRef::Local(i as u32);
            }
        }
        if let Some(&s) = self.gmap.get(name) {
            if s == PROCINFO {
                self.uses_procinfo = true;
            }
            return VarRef::Global(s);
        }
        let s = self.gnames.len() as u32;
        self.gmap.insert(name.to_string(), s);
        self.gnames.push(name.to_string());
        self.gkind.push(Kind::Unknown);
        VarRef::Global(s)
    }

    fn var_name(&self, ctx: Option<u32>, v: VarRef) -> String {
        match v {
            VarRef::Global(s) => self.gnames[s as usize].clone(),
            VarRef::Local(i) => ctx.map(|f| self.funcs[f as usize].params[i as usize].clone()).unwrap_or_default(),
        }
    }

    fn kind_mut(&mut self, ctx: Option<u32>, v: VarRef) -> &mut Kind {
        match v {
            VarRef::Global(s) => &mut self.gkind[s as usize],
            VarRef::Local(i) => &mut self.funcs[ctx.unwrap_or(0) as usize].kinds[i as usize],
        }
    }

    fn mark(&mut self, v: VarRef, k: Kind) -> PR<()> {
        let ctx = self.cur;
        let cur = self.kind_mut(ctx, v);
        if *cur == Kind::Unknown {
            *cur = k;
            return Ok(());
        }
        if *cur != k {
            let name = self.var_name(ctx, v);
            return if k == Kind::Array {
                self.err(&format!("can't use scalar `{name}' as an array"))
            } else {
                self.err(&format!("can't use array `{name}' in a scalar context"))
            };
        }
        Ok(())
    }

    fn scalar_var(&mut self, name: &str) -> PR<Expr> {
        let v = self.var_ref(name);
        self.mark(v, Kind::Scalar)?;
        Ok(match v {
            VarRef::Global(NF) => Expr::NF,
            VarRef::Global(s) => {
                if s == RT {
                    self.uses_rt = true;
                }
                Expr::Var(s)
            }
            VarRef::Local(i) => Expr::Local(i),
        })
    }

    fn array_name(&mut self) -> PR<VarRef> {
        match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                if self.fmap.contains_key(&n) && self.cur.is_none_or(|f| !self.funcs[f as usize].params.contains(&n)) {
                    return self.err(&format!("function name `{n}' used as array"));
                }
                let v = self.var_ref(&n);
                self.mark(v, Kind::Array)?;
                Ok(v)
            }
            _ => self.syntax(),
        }
    }

    fn compile_regex(&mut self, body: Vec<u8>) -> PR<Expr> {
        let re = Re::new(&body, false).map_err(|e| format!("line {}: regular expression /{}/: {}", self.line(), String::from_utf8_lossy(&body), e))?;
        let i = self.regexes.len() as u32;
        self.regexes.push((body, Rc::new(re)));
        Ok(Expr::Regex(i))
    }

    // ---- program structure ----

    fn program(&mut self) -> PR<()> {
        loop {
            while matches!(self.peek(), Tok::Newline | Tok::Semi) {
                self.advance();
            }
            match self.peek() {
                Tok::Eof => return Ok(()),
                Tok::Function => self.function()?,
                Tok::Begin | Tok::End | Tok::BeginFile | Tok::EndFile => {
                    let which = self.advance();
                    self.opt_nl();
                    if *self.peek() != Tok::LBrace {
                        return self.err(&format!("{} blocks must have an action part", tok_desc(&which).to_uppercase()));
                    }
                    self.advance();
                    let b = self.block()?;
                    match which {
                        Tok::Begin => self.begin.push(b),
                        Tok::End => self.end.push(b),
                        Tok::BeginFile => self.beginfile.push(b),
                        _ => self.endfile.push(b),
                    }
                }
                _ => {
                    let pattern = if *self.peek() == Tok::LBrace {
                        Pattern::All
                    } else {
                        let e = self.expr()?;
                        if self.eat(&Tok::Comma) {
                            self.opt_nl();
                            let e2 = self.expr()?;
                            self.nranges += 1;
                            Pattern::Range(e, e2, self.nranges - 1)
                        } else {
                            Pattern::Expr(e)
                        }
                    };
                    let action = if self.eat(&Tok::LBrace) {
                        Some(self.block()?)
                    } else {
                        if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
                            return self.syntax();
                        }
                        None
                    };
                    self.rules.push(Rule { pattern, action });
                }
            }
        }
    }

    fn function(&mut self) -> PR<()> {
        self.advance();
        let line = self.line();
        let name = match self.advance() {
            Tok::Name(n) | Tok::FuncName(n) => n,
            _ => return Err(format!("line {line}: syntax error in function definition")),
        };
        if self.gmap.get(&name).is_some_and(|&s| s < NSPECIAL) {
            return self.err(&format!("cannot use special variable `{name}' as a function name"));
        }
        self.expect(Tok::LParen)?;
        let mut params: Vec<String> = Vec::new();
        loop {
            self.opt_nl();
            match self.advance() {
                Tok::RParen => break,
                Tok::Name(p) => {
                    if params.contains(&p) {
                        return self.err(&format!("function `{name}': duplicate parameter `{p}'"));
                    }
                    if p == name {
                        return self.err(&format!("function `{name}': can't use function name as parameter name"));
                    }
                    if SPECIAL_NAMES.contains(&p.as_str()) {
                        return self.err(&format!("function `{name}': can't use special variable `{p}' as a parameter"));
                    }
                    params.push(p);
                    self.opt_nl();
                    match self.advance() {
                        Tok::Comma => {}
                        Tok::RParen => break,
                        _ => return self.err("syntax error in parameter list"),
                    }
                }
                _ => return self.err("syntax error in parameter list"),
            }
        }
        let fi = self.func_id(&name);
        if self.funcs[fi as usize].body.is_some() {
            return self.err(&format!("function `{name}' redefined"));
        }
        let np = params.len();
        self.funcs[fi as usize].params = params;
        self.funcs[fi as usize].kinds = vec![Kind::Unknown; np];
        self.opt_nl();
        self.expect(Tok::LBrace)?;
        self.cur = Some(fi);
        let body = self.block()?;
        self.cur = None;
        self.funcs[fi as usize].body = Some(body);
        Ok(())
    }

    /// Statements up to the closing brace (the opening one is consumed).
    fn block(&mut self) -> PR<Vec<Stmt>> {
        let mut v = Vec::new();
        loop {
            while matches!(self.peek(), Tok::Newline | Tok::Semi) {
                self.advance();
            }
            match self.peek() {
                Tok::RBrace => {
                    self.advance();
                    return Ok(v);
                }
                Tok::Eof => return self.err("unexpected end of program, missing }"),
                _ => v.push(self.stmt()?),
            }
        }
    }

    fn end_simple(&mut self) -> PR<()> {
        match self.peek() {
            Tok::Semi | Tok::Newline => {
                self.advance();
                Ok(())
            }
            Tok::RBrace | Tok::Eof | Tok::Else => Ok(()),
            _ => self.syntax(),
        }
    }

    fn body_stmt(&mut self) -> PR<Stmt> {
        if self.eat(&Tok::Semi) {
            return Ok(Stmt::Nop);
        }
        self.opt_nl();
        self.stmt()
    }

    fn stmt(&mut self) -> PR<Stmt> {
        self.depth()?;
        match self.peek() {
            Tok::LBrace => {
                self.advance();
                Ok(Stmt::Block(self.block()?))
            }
            Tok::If => {
                self.advance();
                self.expect(Tok::LParen)?;
                let c = self.expr()?;
                self.expect(Tok::RParen)?;
                let then = self.body_stmt()?;
                let save = self.pos;
                while matches!(self.peek(), Tok::Newline | Tok::Semi) {
                    self.advance();
                }
                if self.eat(&Tok::Else) {
                    self.opt_nl();
                    let els = self.stmt()?;
                    Ok(Stmt::If(c, Box::new(then), Some(Box::new(els))))
                } else {
                    self.pos = save;
                    Ok(Stmt::If(c, Box::new(then), None))
                }
            }
            Tok::While => {
                self.advance();
                self.expect(Tok::LParen)?;
                let c = self.expr()?;
                self.expect(Tok::RParen)?;
                self.loops += 1;
                let b = self.body_stmt();
                self.loops -= 1;
                Ok(Stmt::While(c, Box::new(b?)))
            }
            Tok::Do => {
                self.advance();
                self.opt_nl();
                self.loops += 1;
                let b = self.stmt();
                self.loops -= 1;
                let b = b?;
                while matches!(self.peek(), Tok::Newline | Tok::Semi) {
                    self.advance();
                }
                self.expect(Tok::While)?;
                self.expect(Tok::LParen)?;
                let c = self.expr()?;
                self.expect(Tok::RParen)?;
                self.end_simple()?;
                Ok(Stmt::Do(Box::new(b), c))
            }
            Tok::For => self.for_stmt(),
            Tok::Semi => {
                self.advance();
                Ok(Stmt::Nop)
            }
            _ => {
                let s = self.simple_stmt()?;
                self.end_simple()?;
                Ok(s)
            }
        }
    }

    fn for_stmt(&mut self) -> PR<Stmt> {
        self.advance();
        self.expect(Tok::LParen)?;
        // for (k in a)
        let forin = |p: &Parser, off: usize| {
            matches!(p.peek_at(off), Tok::Name(_))
                && *p.peek_at(off + 1) == Tok::In
                && matches!(p.peek_at(off + 2), Tok::Name(_))
                && *p.peek_at(off + 3) == Tok::RParen
        };
        let paren = *self.peek() == Tok::LParen && forin(self, 1) && *self.peek_at(5) == Tok::RParen;
        if forin(self, 0) || paren {
            if paren {
                self.advance();
            }
            let name = match self.advance() {
                Tok::Name(n) => n,
                _ => unreachable!(),
            };
            let var = self.scalar_var(&name)?;
            let lv = to_lval(var).map_err(|_| format!("line {}: bad for-in variable", self.line()))?;
            self.advance(); // in
            let arr = self.array_name()?;
            self.expect(Tok::RParen)?;
            if paren {
                self.expect(Tok::RParen)?;
            }
            self.loops += 1;
            let b = self.body_stmt();
            self.loops -= 1;
            return Ok(Stmt::ForIn(lv, arr, Box::new(b?)));
        }
        let init = if *self.peek() == Tok::Semi { None } else { Some(Box::new(self.simple_stmt()?)) };
        self.opt_nl();
        self.expect(Tok::Semi)?;
        self.opt_nl();
        let cond = if *self.peek() == Tok::Semi { None } else { Some(self.expr()?) };
        self.opt_nl();
        self.expect(Tok::Semi)?;
        self.opt_nl();
        let incr = if *self.peek() == Tok::RParen { None } else { Some(Box::new(self.simple_stmt()?)) };
        self.opt_nl();
        self.expect(Tok::RParen)?;
        self.loops += 1;
        let b = self.body_stmt();
        self.loops -= 1;
        Ok(Stmt::For(init, cond, incr, Box::new(b?)))
    }

    fn opt_expr(&mut self) -> PR<Option<Expr>> {
        if self.is_term() { Ok(None) } else { Ok(Some(self.expr()?)) }
    }

    fn simple_stmt(&mut self) -> PR<Stmt> {
        let line = self.line();
        match self.peek() {
            Tok::Print | Tok::Printf => self.print_stmt(),
            Tok::Next => {
                self.advance();
                Ok(Stmt::Next)
            }
            Tok::NextFile => {
                self.advance();
                Ok(Stmt::NextFile)
            }
            Tok::Exit => {
                self.advance();
                Ok(Stmt::Exit(self.opt_expr()?, line))
            }
            Tok::Return => {
                if self.cur.is_none() {
                    return self.err("return outside function body");
                }
                self.advance();
                Ok(Stmt::Return(self.opt_expr()?))
            }
            Tok::Break | Tok::Continue => {
                if self.loops == 0 {
                    return self.err(&format!("{} is not allowed outside a loop", tok_desc(self.peek())));
                }
                let b = *self.peek() == Tok::Break;
                self.advance();
                Ok(if b { Stmt::Break } else { Stmt::Continue })
            }
            Tok::Delete => {
                self.advance();
                let paren = self.eat(&Tok::LParen);
                let arr = self.array_name()?;
                let subs = if self.eat(&Tok::LBracket) { Some(self.subscripts()?) } else { None };
                if paren {
                    self.expect(Tok::RParen)?;
                }
                Ok(Stmt::Delete(arr, subs))
            }
            _ => Ok(Stmt::Expr(self.expr()?, line)),
        }
    }

    fn print_stmt(&mut self) -> PR<Stmt> {
        let line = self.line();
        let is_printf = self.advance() == Tok::Printf;
        let redir_tok = |t: &Tok| matches!(t, Tok::Gt | Tok::Append | Tok::Pipe);
        let mut args = Vec::new();
        if self.is_term() || redir_tok(self.peek()) {
        } else if *self.peek() == Tok::LParen {
            let save = self.pos;
            let trial = (|| -> PR<Vec<Expr>> {
                self.advance();
                let sg = std::mem::replace(&mut self.no_gt, false);
                let r = self.expr_list(Tok::RParen);
                self.no_gt = sg;
                r
            })();
            match trial {
                Ok(l) if self.is_term() || redir_tok(self.peek()) => args = l,
                _ => {
                    self.pos = save;
                    args = self.print_list()?;
                }
            }
        } else {
            args = self.print_list()?;
        }
        let redir = match self.peek() {
            Tok::Gt | Tok::Append | Tok::Pipe => {
                let k = match self.advance() {
                    Tok::Gt => RedirKind::Write,
                    Tok::Append => RedirKind::Append,
                    _ => RedirKind::Pipe,
                };
                let sg = std::mem::replace(&mut self.no_gt, true);
                let t = self.concat();
                self.no_gt = sg;
                Some((k, t?))
            }
            Tok::PipeAmp => return self.err("coprocesses (|&) are not supported"),
            _ => None,
        };
        if is_printf {
            if args.is_empty() {
                return self.err("printf: no format");
            }
            Ok(Stmt::Printf(args, redir, line))
        } else {
            Ok(Stmt::Print(args, redir, line))
        }
    }

    fn print_list(&mut self) -> PR<Vec<Expr>> {
        let sg = std::mem::replace(&mut self.no_gt, true);
        let r = (|| {
            let mut v = vec![self.expr()?];
            while self.eat(&Tok::Comma) {
                self.opt_nl();
                v.push(self.expr()?);
            }
            Ok(v)
        })();
        self.no_gt = sg;
        r
    }

    /// Comma-separated expressions up to `close` (consumed).
    fn expr_list(&mut self, close: Tok) -> PR<Vec<Expr>> {
        let mut v = Vec::new();
        self.opt_nl();
        if self.eat(&close) {
            return Ok(v);
        }
        loop {
            v.push(self.expr()?);
            self.opt_nl();
            if self.eat(&Tok::Comma) {
                self.opt_nl();
                continue;
            }
            self.expect(close)?;
            return Ok(v);
        }
    }

    fn subscripts(&mut self) -> PR<Vec<Expr>> {
        let sg = std::mem::replace(&mut self.no_gt, false);
        let r = self.expr_list(Tok::RBracket);
        self.no_gt = sg;
        let r = r?;
        if r.is_empty() {
            return self.err("empty subscript");
        }
        Ok(r)
    }

    // ---- expressions ----

    pub fn expr(&mut self) -> PR<Expr> {
        self.depth()?;
        let saved = self.chain;
        if saved == 0 {
            self.chain = 1;
        }
        let r = self.ternary();
        if saved == 0 {
            self.chain = 0;
        }
        r
    }

    fn ternary(&mut self) -> PR<Expr> {
        let c = self.or()?;
        if *self.peek() == Tok::Question {
            self.advance();
            self.opt_nl();
            let a = self.ternary()?;
            self.opt_nl();
            self.expect(Tok::Colon)?;
            self.opt_nl();
            let b = self.ternary()?;
            return Ok(Expr::Cond(Box::new(c), Box::new(a), Box::new(b)));
        }
        let op = match self.peek() {
            Tok::Assign => None,
            Tok::AddAssign => Some(Op::Add),
            Tok::SubAssign => Some(Op::Sub),
            Tok::MulAssign => Some(Op::Mul),
            Tok::DivAssign => Some(Op::Div),
            Tok::ModAssign => Some(Op::Mod),
            Tok::PowAssign => Some(Op::Pow),
            _ => return Ok(c),
        };
        if !is_lvalue(&c) {
            return self.syntax();
        }
        self.advance();
        self.opt_nl();
        let lv = match to_lval(c) {
            Ok(l) => l,
            Err(_) => return self.syntax(),
        };
        let rhs = self.ternary()?;
        Ok(match op {
            None => Expr::Assign(Box::new(lv), Box::new(rhs)),
            Some(o) => Expr::AugAssign(o, Box::new(lv), Box::new(rhs)),
        })
    }

    fn or(&mut self) -> PR<Expr> {
        let mut l = self.and()?;
        while *self.peek() == Tok::Or {
            self.advance();
            self.opt_nl();
            self.chain_step()?;
            let r = self.and()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> PR<Expr> {
        let mut l = self.in_()?;
        while *self.peek() == Tok::And {
            self.advance();
            self.opt_nl();
            self.chain_step()?;
            let r = self.in_()?;
            l = Expr::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn in_(&mut self) -> PR<Expr> {
        let mut l = self.match_()?;
        while *self.peek() == Tok::In {
            self.advance();
            let a = self.array_name()?;
            l = Expr::In(vec![l], a);
        }
        Ok(l)
    }

    fn match_(&mut self) -> PR<Expr> {
        let mut l = self.cmp()?;
        loop {
            let neg = match self.peek() {
                Tok::Match => false,
                Tok::NoMatch => true,
                _ => return Ok(l),
            };
            self.advance();
            self.chain_step()?;
            let r = self.cmp()?;
            self.wants_cr |= matches!(&r, Expr::Str(s) if s.contains(&b'\r'));
            l = Expr::Match(neg, Box::new(l), Box::new(r));
        }
    }

    fn cmp(&mut self) -> PR<Expr> {
        let mut l = self.concat_pipe()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => CmpOp::Lt,
                Tok::Le => CmpOp::Le,
                Tok::Ne => CmpOp::Ne,
                Tok::Eq => CmpOp::Eq,
                Tok::Ge => CmpOp::Ge,
                Tok::Gt if !self.no_gt => CmpOp::Gt,
                _ => return Ok(l),
            };
            self.advance();
            self.chain_step()?;
            let r = self.concat_pipe()?;
            l = Expr::Cmp(op, Box::new(l), Box::new(r));
        }
    }

    fn concat_pipe(&mut self) -> PR<Expr> {
        let mut l = self.concat()?;
        loop {
            match (self.peek(), self.peek_at(1)) {
                (Tok::Pipe, Tok::Getline) => {
                    self.advance();
                    self.advance();
                    let lv = self.opt_getline_lval()?;
                    l = Expr::Getline(GetKind::Cmd, lv, Some(Box::new(l)));
                }
                (Tok::PipeAmp, _) => return self.err("coprocesses (|&) are not supported"),
                _ => return Ok(l),
            }
        }
    }

    fn concat_start(&self) -> bool {
        matches!(
            self.peek(),
            Tok::Number(_)
                | Tok::Str(_)
                | Tok::Name(_)
                | Tok::FuncName(_)
                | Tok::Builtin(_)
                | Tok::Dollar
                | Tok::LParen
                | Tok::Incr
                | Tok::Decr
                | Tok::Not
        ) && !(*self.peek() == Tok::Not && self.no_gt)
    }

    fn concat(&mut self) -> PR<Expr> {
        let first = self.additive()?;
        if !self.concat_start() {
            return Ok(first);
        }
        let mut parts = Vec::new();
        let push = |parts: &mut Vec<Expr>, e: Expr| match e {
            Expr::Concat(v) => parts.extend(v),
            e => parts.push(e),
        };
        push(&mut parts, first);
        while self.concat_start() {
            let e = self.additive()?;
            push(&mut parts, e);
        }
        Ok(Expr::Concat(parts))
    }

    fn additive(&mut self) -> PR<Expr> {
        let mut l = self.mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => Op::Add,
                Tok::Minus => Op::Sub,
                _ => return Ok(l),
            };
            self.advance();
            self.chain_step()?;
            let r = self.mul()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn mul(&mut self) -> PR<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => Op::Mul,
                Tok::Slash => Op::Div,
                Tok::Percent => Op::Mod,
                _ => return Ok(l),
            };
            self.advance();
            self.chain_step()?;
            let r = self.unary()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn unary(&mut self) -> PR<Expr> {
        self.depth()?;
        match self.peek() {
            Tok::Not => {
                self.advance();
                Ok(Expr::Not(Box::new(self.unary()?)))
            }
            Tok::Minus => {
                self.advance();
                let e = self.unary()?;
                Ok(match e {
                    Expr::Num(n) => Expr::Num(-n),
                    e => Expr::Neg(Box::new(e)),
                })
            }
            Tok::Plus => {
                self.advance();
                Ok(Expr::UPlus(Box::new(self.unary()?)))
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> PR<Expr> {
        let base = self.postfix()?;
        if *self.peek() == Tok::Pow {
            self.advance();
            let e = self.unary()?;
            return Ok(Expr::Bin(Op::Pow, Box::new(base), Box::new(e)));
        }
        Ok(base)
    }

    fn postfix(&mut self) -> PR<Expr> {
        let e = self.primary()?;
        if matches!(self.peek(), Tok::Incr | Tok::Decr) && is_lvalue(&e) {
            let d = if self.advance() == Tok::Incr { 1.0 } else { -1.0 };
            let lv = to_lval(e).map_err(|_| "bad lvalue".to_string())?;
            return Ok(Expr::IncDec(Box::new(lv), d, true));
        }
        Ok(e)
    }

    fn dollar_operand(&mut self) -> PR<Expr> {
        self.depth()?;
        match self.peek() {
            Tok::Incr | Tok::Decr => {
                let d = if self.advance() == Tok::Incr { 1.0 } else { -1.0 };
                let e = self.primary()?;
                match to_lval(e) {
                    Ok(lv) => Ok(Expr::IncDec(Box::new(lv), d, false)),
                    Err(_) => self.err("++ or -- applied to a non-lvalue"),
                }
            }
            Tok::Minus => {
                self.advance();
                Ok(Expr::Neg(Box::new(self.dollar_operand()?)))
            }
            Tok::Plus => {
                self.advance();
                Ok(Expr::UPlus(Box::new(self.dollar_operand()?)))
            }
            Tok::Not => {
                self.advance();
                Ok(Expr::Not(Box::new(self.dollar_operand()?)))
            }
            _ => self.primary(),
        }
    }

    fn opt_getline_lval(&mut self) -> PR<Option<Box<LVal>>> {
        match self.peek().clone() {
            Tok::Dollar => {
                self.advance();
                let e = self.dollar_operand()?;
                Ok(Some(Box::new(LVal::Field(e))))
            }
            Tok::Name(n) => {
                self.advance();
                let e = if self.eat(&Tok::LBracket) {
                    let subs = self.subscripts()?;
                    let v = self.var_ref(&n);
                    self.mark(v, Kind::Array)?;
                    Expr::Index(v, subs)
                } else {
                    self.scalar_var(&n)?
                };
                Ok(Some(Box::new(to_lval(e).map_err(|_| "bad getline target".to_string())?)))
            }
            _ => Ok(None),
        }
    }

    fn call_args(&mut self, callee: Option<u32>) -> PR<Vec<Expr>> {
        let sg = std::mem::replace(&mut self.no_gt, false);
        let r = self.call_args_inner(callee);
        self.no_gt = sg;
        r
    }

    fn call_args_inner(&mut self, callee: Option<u32>) -> PR<Vec<Expr>> {
        let mut v = Vec::new();
        self.opt_nl();
        if self.eat(&Tok::RParen) {
            return Ok(v);
        }
        loop {
            self.opt_nl();
            let line = self.line();
            let bare = match (self.peek(), self.peek_at(1)) {
                (Tok::Name(n), Tok::Comma | Tok::RParen) => Some(n.clone()),
                _ => None,
            };
            let is_param = |p: &Parser, n: &str| p.cur.is_some_and(|f| p.funcs[f as usize].params.iter().any(|x| x == n));
            let arg = match bare {
                Some(n) if !self.fmap.contains_key(&n) || is_param(self, &n) => {
                    let v0 = self.var_ref(&n);
                    match v0 {
                        VarRef::Global(s) if s < NSPECIAL && !special_is_array(s) => {
                            self.advance();
                            self.scalar_var(&n)?
                        }
                        _ => {
                            self.advance();
                            if let Some(c) = callee {
                                self.links.push(Link { callee: c, pos: v.len(), ctx: self.cur, var: v0, line });
                            }
                            Expr::ArgName(v0)
                        }
                    }
                }
                _ => self.expr()?,
            };
            v.push(arg);
            self.opt_nl();
            if self.eat(&Tok::Comma) {
                continue;
            }
            self.expect(Tok::RParen)?;
            return Ok(v);
        }
    }

    /// An array argument to a builtin (split, asort, match...).
    fn array_arg(&mut self) -> PR<Expr> {
        self.opt_nl();
        let v = self.array_name()?;
        Ok(Expr::ArgName(v))
    }

    fn builtin(&mut self, b: Bi) -> PR<Expr> {
        let line = self.line();
        if b == Bi::Length && *self.peek() != Tok::LParen {
            return Ok(Expr::Builtin(b, Vec::new()));
        }
        self.expect(Tok::LParen)?;
        let sg = std::mem::replace(&mut self.no_gt, false);
        let looked = self.wants_cr;
        let r = (|| -> PR<Vec<Expr>> {
            let mut args: Vec<Expr> = Vec::new();
            self.opt_nl();
            if self.eat(&Tok::RParen) {
                return Ok(args);
            }
            loop {
                self.opt_nl();
                let i = args.len();
                let arr_pos = match b {
                    Bi::Split => i == 1 || i == 3,
                    Bi::Asort | Bi::Asorti => i < 2,
                    Bi::Match => i == 2,
                    _ => false,
                };
                let a = if arr_pos {
                    self.array_arg()?
                } else if matches!(b, Bi::Length | Bi::Isarray)
                    && matches!(self.peek(), Tok::Name(_))
                    && *self.peek_at(1) == Tok::RParen
                {
                    let n = match self.advance() {
                        Tok::Name(n) => n,
                        _ => unreachable!(),
                    };
                    let v = self.var_ref(&n);
                    match v {
                        VarRef::Global(NF) => Expr::NF,
                        VarRef::Global(s) if s < NSPECIAL && !special_is_array(s) => Expr::Var(s),
                        v => Expr::ArgName(v),
                    }
                } else {
                    self.expr()?
                };
                args.push(a);
                self.opt_nl();
                if self.eat(&Tok::Comma) {
                    continue;
                }
                self.expect(Tok::RParen)?;
                return Ok(args);
            }
        })();
        self.no_gt = sg;
        let args = r?;
        let (mn, mx) = b.arity();
        if args.len() < mn || args.len() > mx {
            return Err(format!("line {line}: {}: wrong number of arguments", format!("{b:?}").to_lowercase()));
        }
        if matches!(b, Bi::Sub | Bi::Gsub) && args.len() == 3 && !is_lvalue(&args[2]) {
            return Err(format!("line {line}: {}: third argument is not a changeable object", format!("{b:?}").to_lowercase()));
        }
        // A string that is searched for.
        let sought = match b {
            Bi::Sub | Bi::Gsub => args.first(),
            Bi::Match | Bi::Index => args.get(1),
            Bi::Split => args.get(2),
            _ => None,
        };
        self.wants_cr |= matches!(sought, Some(Expr::Str(s)) if s.contains(&b'\r'));
        // What only removes them does without: they are gone as part of the line end.
        if matches!(b, Bi::Sub | Bi::Gsub | Bi::Gensub) && matches!(&args[1], Expr::Str(s) if s.is_empty()) {
            self.wants_cr = looked;
        }
        Ok(Expr::Builtin(b, args))
    }

    fn primary(&mut self) -> PR<Expr> {
        self.depth()?;
        let line = self.line();
        match self.peek().clone() {
            Tok::Number(n) => {
                self.advance();
                Ok(Expr::Num(n))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr::Str(Rc::from(s)))
            }
            Tok::Regex(r) => {
                self.advance();
                self.wants_cr |= qcore::crlf::asks_for_cr(&r);
                self.compile_regex(r)
            }
            Tok::Dollar => {
                self.advance();
                let e = self.dollar_operand()?;
                Ok(Expr::Field(Box::new(e)))
            }
            Tok::Incr | Tok::Decr => {
                let d = if self.advance() == Tok::Incr { 1.0 } else { -1.0 };
                let e = self.primary()?;
                match to_lval(e) {
                    Ok(lv) => Ok(Expr::IncDec(Box::new(lv), d, false)),
                    Err(_) => self.err("++ or -- applied to a non-lvalue"),
                }
            }
            Tok::Minus | Tok::Plus | Tok::Not => self.unary(),
            Tok::LParen => {
                self.advance();
                let sg = std::mem::replace(&mut self.no_gt, false);
                let r = (|| -> PR<Expr> {
                    self.opt_nl();
                    let e = self.expr()?;
                    self.opt_nl();
                    if *self.peek() == Tok::Comma {
                        let mut list = vec![e];
                        while self.eat(&Tok::Comma) {
                            self.opt_nl();
                            list.push(self.expr()?);
                            self.opt_nl();
                        }
                        self.expect(Tok::RParen)?;
                        if *self.peek() != Tok::In {
                            return self.syntax();
                        }
                        self.advance();
                        let a = self.array_name()?;
                        return Ok(Expr::In(list, a));
                    }
                    self.expect(Tok::RParen)?;
                    Ok(e)
                })();
                self.no_gt = sg;
                r
            }
            Tok::Name(n) => {
                self.advance();
                if self.fmap.contains_key(&n) && self.cur.is_none_or(|f| !self.funcs[f as usize].params.contains(&n)) {
                    return self.err(&format!("function `{n}' used as a variable"));
                }
                if self.eat(&Tok::LBracket) {
                    let subs = self.subscripts()?;
                    let v = self.var_ref(&n);
                    self.mark(v, Kind::Array)?;
                    Ok(Expr::Index(v, subs))
                } else {
                    self.scalar_var(&n)
                }
            }
            Tok::FuncName(n) => {
                self.advance();
                self.advance(); // (
                if self.gmap.get(&n).is_some_and(|&s| s < NSPECIAL) {
                    return self.err(&format!("`{n}' is not a function"));
                }
                let fi = self.func_id(&n);
                let args = self.call_args(Some(fi))?;
                self.calls.push((fi, args.len(), line));
                Ok(Expr::Call(fi, args))
            }
            Tok::Builtin(b) => {
                self.advance();
                self.builtin(b)
            }
            Tok::Getline => {
                self.advance();
                let lv = self.opt_getline_lval()?;
                if self.eat(&Tok::Lt) {
                    let f = self.primary()?;
                    Ok(Expr::Getline(GetKind::File, lv, Some(Box::new(f))))
                } else {
                    Ok(Expr::Getline(GetKind::Simple, lv, None))
                }
            }
            _ => self.syntax(),
        }
    }

    // ---- finish ----

    fn finish(mut self) -> Result<Program, String> {
        for f in &self.funcs {
            if f.body.is_none() {
                return Err(format!("line {}: function `{}' called but never defined", f.first_line, f.name));
            }
        }
        for f in &self.funcs {
            if let Some(&s) = self.gmap.get(&f.name) {
                if self.gkind[s as usize] != Kind::Unknown || s >= NSPECIAL {
                    return Err(format!("function name `{}' previously used as a variable", f.name));
                }
            }
        }
        for &(fi, n, line) in &self.calls {
            let f = &self.funcs[fi as usize];
            if n > f.params.len() {
                return Err(format!("line {line}: function `{}' called with more arguments than declared", f.name));
            }
        }
        // propagate array-ness through bare-name arguments until stable
        loop {
            let mut changed = false;
            for i in 0..self.links.len() {
                let (callee, pos, ctx, var, line) = {
                    let l = &self.links[i];
                    (l.callee, l.pos, l.ctx, l.var, l.line)
                };
                if pos >= self.funcs[callee as usize].kinds.len() {
                    continue;
                }
                let pk = self.funcs[callee as usize].kinds[pos];
                let vk = *self.kind_mut(ctx, var);
                match (pk, vk) {
                    (Kind::Array, Kind::Unknown) => {
                        *self.kind_mut(ctx, var) = Kind::Array;
                        changed = true;
                    }
                    (Kind::Unknown, Kind::Array) => {
                        self.funcs[callee as usize].kinds[pos] = Kind::Array;
                        changed = true;
                    }
                    (Kind::Array, Kind::Scalar) => {
                        let name = self.var_name(ctx, var);
                        return Err(format!(
                            "line {line}: function `{}': can't pass scalar `{name}' as array parameter",
                            self.funcs[callee as usize].name
                        ));
                    }
                    (Kind::Scalar, Kind::Array) => {
                        let name = self.var_name(ctx, var);
                        return Err(format!(
                            "line {line}: function `{}': can't pass array `{name}' as scalar parameter",
                            self.funcs[callee as usize].name
                        ));
                    }
                    _ => {}
                }
            }
            if !changed {
                break;
            }
        }
        let funcs = std::mem::take(&mut self.funcs)
            .into_iter()
            .map(|f| Func {
                name: f.name,
                nparams: f.params.len(),
                is_array: f.kinds.iter().map(|k| *k == Kind::Array).collect(),
                body: f.body.unwrap_or_default(),
            })
            .collect();
        Ok(Program {
            begin: self.begin,
            end: self.end,
            beginfile: self.beginfile,
            endfile: self.endfile,
            rules: self.rules,
            funcs,
            regexes: self.regexes,
            global_array: self.gkind.iter().map(|k| *k == Kind::Array).collect(),
            global_names: self.gnames,
            nranges: self.nranges,
            uses_rt: self.uses_rt,
            uses_procinfo: self.uses_procinfo,
            wants_cr: self.wants_cr,
        })
    }
}
