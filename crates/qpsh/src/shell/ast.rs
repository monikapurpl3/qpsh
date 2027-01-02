//! Shell abstract syntax tree. Plain data: `Send + Sync`, shared via `Arc`.

use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum WordPart {
    /// Unquoted literal text (glob characters active, not field-split).
    Lit(String),
    /// Quoted literal text ('...', \x, or literal text inside "...").
    Quoted(String),
    /// "..." — parts inside are not split or globbed.
    DQuoted(Vec<WordPart>),
    Param(Box<ParamExp>),
    CmdSub(Arc<Node>),
    Arith(Word),
    /// In arithmetic, the `[...]` with something to expand in it that
    /// follows this name. Only at run time is it known whether that is a
    /// number or the key of an associative array.
    ArithIndex(String, Word),
    /// `$name` before a `{`, whose braces may add to the name.
    Bare(String),
    /// The value in `declare name=value`: one field, whatever it holds.
    Value(Word),
    /// `~` or `~user` at the start of a word (or after : / = in assignments).
    Tilde(String),
    /// `<(cmd)` (false) or `>(cmd)` (true).
    ProcSub(Arc<Node>, bool),
    /// Array literal in a declaration builtin argument: `declare a=(x y)`.
    ArrayLit(Vec<ArrayElem>),
    /// A `${...}` qpsh can't parse: as in bash, an error when it is
    /// expanded ("bad substitution", status 1), not when it is read.
    BadSubst(String),
}

/// An element of an array literal: `value`, `[key]=value`, `[key]+=value`.
#[derive(Debug, Clone)]
pub struct ArrayElem {
    pub key: Option<Word>,
    pub value: Word,
    pub append: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Word {
    pub parts: Vec<WordPart>,
    /// The source text, for words in function definitions (declare -f).
    /// One pointer wide: every word of every script carries the field.
    pub raw: Option<Arc<String>>,
}

impl Word {
    pub fn lit(s: &str) -> Word {
        Word { raw: None, parts: vec![WordPart::Lit(s.to_string())] }
    }

    /// The word as plain text if it consists only of unquoted literals.
    pub fn as_plain(&self) -> Option<String> {
        let mut s = String::new();
        for p in &self.parts {
            match p {
                WordPart::Lit(t) => s.push_str(t),
                _ => return None,
            }
        }
        Some(s)
    }

    /// True if any part is quoted (affects heredoc delimiters).
    pub fn has_quotes(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, WordPart::Quoted(_) | WordPart::DQuoted(_)))
    }

    /// Text with quotes removed, without expansion (heredoc delimiters).
    pub fn unquoted_text(&self) -> String {
        fn go(parts: &[WordPart], out: &mut String) {
            for p in parts {
                match p {
                    WordPart::Lit(t) | WordPart::Quoted(t) => out.push_str(t),
                    WordPart::DQuoted(inner) => go(inner, out),
                    WordPart::Bare(n) => out.push_str(&format!("${n}")),
                    WordPart::Value(w) => go(&w.parts, out),
                    WordPart::Tilde(u) => {
                        out.push('~');
                        out.push_str(u);
                    }
                    WordPart::Param(p) => {
                        out.push('$');
                        out.push_str(&p.name);
                    }
                    _ => {}
                }
            }
        }
        let mut s = String::new();
        go(&self.parts, &mut s);
        s
    }
}

#[derive(Debug, Clone)]
pub enum ParamOp {
    Plain,
    /// ${#x}
    Length,
    /// ${x:-w} / ${x-w}
    Default(bool, Word),
    Assign(bool, Word),
    Error(bool, Word),
    Alt(bool, Word),
    /// ${x#p} (false) / ${x##p} (true)
    TrimPrefix(bool, Word),
    TrimSuffix(bool, Word),
    /// ${x/p/r}: (all, anchor, pattern, replacement); anchor: 0 none, 1 '#', 2 '%'
    Replace(bool, u8, Word, Option<Word>),
    /// ${x:off} / ${x:off:len} (arithmetic expressions)
    Substr(Word, Option<Word>),
    /// ${x^p} ${x^^p} ${x,p} ${x,,p} ${x~p} ${x~~p}: (op '^' ',' '~', all,
    /// pattern each changed character must match; empty = any)
    Case(char, bool, Word),
    /// ${x@Q} etc.
    Transform(char),
}

#[derive(Debug, Clone)]
pub struct ParamExp {
    /// Variable name, digit string, or one of @ * # ? - $ ! 0
    pub name: String,
    /// `[...]` subscript for arrays.
    pub index: Option<Word>,
    /// `${!name}` indirect / `${!prefix*}` / `${!arr[@]}`
    pub indirect: bool,
    /// Written `${7}`, not `$7`: messages name it as written.
    pub braces: bool,
    pub op: ParamOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirOp {
    In,        // <
    Out,       // >
    Clobber,   // >|
    Append,    // >>
    InOut,     // <>
    DupIn,     // <&
    DupOut,    // >&
    HereDoc,   // << / <<-
    HereStr,   // <<<
    OutErr,    // &>
    AppendErr, // &>>
}

#[derive(Debug, Clone)]
pub struct Redir {
    pub fd: Option<u32>,
    pub op: RedirOp,
    pub target: Word,
    /// Heredoc body (already parsed; literal if the delimiter was quoted).
    pub heredoc: Option<Word>,
    /// `{name}>file`: the shell picks the fd (10 and up) and stores its
    /// number in `name`; `{name}>&-` closes the fd `name` holds.
    pub fd_var: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct Assign {
    /// The source text, in function definitions (declare -f).
    pub raw: Option<Arc<String>>,
    pub name: String,
    pub index: Option<Word>,
    pub append: bool,
    pub value: AssignValue,
}

#[derive(Debug, Clone)]
pub enum AssignValue {
    Scalar(Word),
    /// name=(a b [k]=v)
    Array(Vec<ArrayElem>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseTerm {
    Break,       // ;;
    FallThrough, // ;&
    Continue,    // ;;&
}

#[derive(Debug, Clone)]
pub struct CaseArm {
    pub patterns: Vec<Word>,
    pub body: Node,
    pub term: CaseTerm,
}

#[derive(Debug, Clone)]
pub enum CondExpr {
    Unary(String, Word),
    Binary(String, Word, Word),
    Word(Word),
    Not(Box<CondExpr>),
    /// ( ... ), kept for `declare -f`.
    Group(Box<CondExpr>),
    And(Box<CondExpr>, Box<CondExpr>),
    Or(Box<CondExpr>, Box<CondExpr>),
}

#[derive(Debug, Clone)]
pub enum Node {
    Simple {
        assigns: Vec<Assign>,
        words: Vec<Word>,
        redirs: Vec<Redir>,
        line: u32,
    },
    Pipeline {
        cmds: Vec<Node>,
        bang: bool,
        /// `time`, `time -p`.
        timed: Option<bool>,
        /// `|&` after stage i means stderr also goes into the pipe.
        stderr_pipe: Vec<bool>,
    },
    /// first && / || rest
    AndOr {
        first: Box<Node>,
        rest: Vec<(bool /* is_and */, Node)>,
    },
    /// What was between backquotes and can't be parsed: an error when it runs.
    Bad {
        msg: String,
        line: u32,
        text: Option<String>,
    },
    /// Sequence of commands; bool = run asynchronously (`&`).
    List(Vec<(Node, bool)>),
    /// `coproc NAME command`
    Coproc {
        name: Word,
        body: Box<Node>,
    },
    Subshell {
        body: Box<Node>,
        redirs: Vec<Redir>,
    },
    Group {
        body: Box<Node>,
        redirs: Vec<Redir>,
    },
    If {
        clauses: Vec<(Node, Node)>,
        else_: Option<Box<Node>>,
        redirs: Vec<Redir>,
    },
    Loop {
        until: bool,
        cond: Box<Node>,
        body: Box<Node>,
        redirs: Vec<Redir>,
    },
    For {
        var: String,
        list: Option<Vec<Word>>,
        body: Box<Node>,
        redirs: Vec<Redir>,
        line: u32,
    },
    ArithFor {
        line: u32,
        init: Word,
        cond: Word,
        step: Word,
        body: Box<Node>,
        redirs: Vec<Redir>,
    },
    Select {
        var: String,
        list: Option<Vec<Word>>,
        body: Box<Node>,
        redirs: Vec<Redir>,
    },
    Case {
        line: u32,
        subject: Word,
        arms: Vec<CaseArm>,
        redirs: Vec<Redir>,
    },
    FuncDef {
        name: String,
        body: Arc<Node>,
        /// Where the definition starts (a DEBUG trap reports it on entry).
        line: u32,
        /// And where it ends, for messages.
        end: u32,
    },
    Arith {
        expr: Word,
        redirs: Vec<Redir>,
        line: u32,
    },
    Cond {
        expr: CondExpr,
        redirs: Vec<Redir>,
        line: u32,
    },
    Empty,
}

impl Node {
    pub fn redirs_mut(&mut self) -> Option<&mut Vec<Redir>> {
        match self {
            Node::Subshell { redirs, .. }
            | Node::Group { redirs, .. }
            | Node::If { redirs, .. }
            | Node::Loop { redirs, .. }
            | Node::For { redirs, .. }
            | Node::ArithFor { redirs, .. }
            | Node::Select { redirs, .. }
            | Node::Case { redirs, .. }
            | Node::Arith { redirs, .. }
            | Node::Cond { redirs, .. } => Some(redirs),
            _ => None,
        }
    }
}
