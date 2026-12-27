//! Resolved syntax tree. Variables are slots: globals index `Interp::g`
//! (or `Interp::ga` for arrays), locals are frame-relative.

use crate::regex::Re;
use crate::value::Str;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bi {
    Length,
    Substr,
    Index,
    Split,
    Sub,
    Gsub,
    Match,
    Sprintf,
    Sin,
    Cos,
    Atan2,
    Exp,
    Log,
    Sqrt,
    Int,
    Rand,
    Srand,
    Tolower,
    Toupper,
    System,
    Close,
    Fflush,
    Gensub,
    Systime,
    Strftime,
    Mktime,
    Asort,
    Asorti,
    Strtonum,
    And,
    Or,
    Xor,
    Lshift,
    Rshift,
    Compl,
    Isarray,
}

impl Bi {
    pub fn from_name(s: &str) -> Option<Bi> {
        use Bi::*;
        Some(match s {
            "length" => Length,
            "substr" => Substr,
            "index" => Index,
            "split" => Split,
            "sub" => Sub,
            "gsub" => Gsub,
            "match" => Match,
            "sprintf" => Sprintf,
            "sin" => Sin,
            "cos" => Cos,
            "atan2" => Atan2,
            "exp" => Exp,
            "log" => Log,
            "sqrt" => Sqrt,
            "int" => Int,
            "rand" => Rand,
            "srand" => Srand,
            "tolower" => Tolower,
            "toupper" => Toupper,
            "system" => System,
            "close" => Close,
            "fflush" => Fflush,
            "gensub" => Gensub,
            "systime" => Systime,
            "strftime" => Strftime,
            "mktime" => Mktime,
            "asort" => Asort,
            "asorti" => Asorti,
            "strtonum" => Strtonum,
            "and" => And,
            "or" => Or,
            "xor" => Xor,
            "lshift" => Lshift,
            "rshift" => Rshift,
            "compl" => Compl,
            "isarray" => Isarray,
            _ => return None,
        })
    }
    /// (min, max) argument counts.
    pub fn arity(self) -> (usize, usize) {
        use Bi::*;
        match self {
            Length => (0, 1),
            Substr => (2, 3),
            Index => (2, 2),
            Split => (2, 4),
            Sub | Gsub => (2, 3),
            Match => (2, 3),
            Sprintf => (1, usize::MAX),
            Sin | Cos | Exp | Log | Sqrt | Int => (1, 1),
            Atan2 => (2, 2),
            Rand | Systime => (0, 0),
            Srand => (0, 1),
            Tolower | Toupper | System | Strtonum | Compl | Isarray => (1, 1),
            Close => (1, 2),
            Fflush => (0, 1),
            Gensub => (3, 4),
            Strftime => (0, 3),
            Mktime => (1, 2),
            Asort | Asorti => (1, 3),
            And | Or | Xor => (2, usize::MAX),
            Lshift | Rshift => (2, 2),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarRef {
    Global(u32),
    Local(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GetKind {
    Simple,
    File,
    Cmd,
}

#[derive(Debug)]
pub enum Expr {
    Num(f64),
    Str(Str),
    /// Static regex (index into Program::regexes); as a value: `$0 ~ re`.
    Regex(u32),
    Var(u32),
    Local(u32),
    NF,
    Field(Box<Expr>),
    Index(VarRef, Vec<Expr>),
    In(Vec<Expr>, VarRef),
    Assign(Box<LVal>, Box<Expr>),
    AugAssign(Op, Box<LVal>, Box<Expr>),
    IncDec(Box<LVal>, f64, bool),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    UPlus(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    Match(bool, Box<Expr>, Box<Expr>),
    Concat(Vec<Expr>),
    Call(u32, Vec<Expr>),
    Builtin(Bi, Vec<Expr>),
    Getline(GetKind, Option<Box<LVal>>, Option<Box<Expr>>),
    /// A bare variable name passed as a function/builtin argument (array or
    /// scalar, decided by the callee).
    ArgName(VarRef),
}

#[derive(Debug)]
pub enum LVal {
    Var(u32),
    Local(u32),
    Special(u32),
    Field(Expr),
    Index(VarRef, Vec<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirKind {
    Write,
    Append,
    Pipe,
}

#[derive(Debug)]
pub enum Stmt {
    Expr(Expr, u32),
    Print(Vec<Expr>, Option<(RedirKind, Expr)>, u32),
    Printf(Vec<Expr>, Option<(RedirKind, Expr)>, u32),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    Do(Box<Stmt>, Expr),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Box<Stmt>>, Box<Stmt>),
    ForIn(LVal, VarRef, Box<Stmt>),
    Block(Vec<Stmt>),
    Next,
    NextFile,
    Exit(Option<Expr>, u32),
    Return(Option<Expr>),
    Break,
    Continue,
    Delete(VarRef, Option<Vec<Expr>>),
    Nop,
}

pub enum Pattern {
    All,
    Expr(Expr),
    Range(Expr, Expr, usize),
}

pub struct Rule {
    pub pattern: Pattern,
    pub action: Option<Vec<Stmt>>,
}

pub struct Func {
    pub name: String,
    pub nparams: usize,
    pub is_array: Vec<bool>,
    pub body: Vec<Stmt>,
}

pub struct Program {
    pub begin: Vec<Vec<Stmt>>,
    pub end: Vec<Vec<Stmt>>,
    pub beginfile: Vec<Vec<Stmt>>,
    pub endfile: Vec<Vec<Stmt>>,
    pub rules: Vec<Rule>,
    pub funcs: Vec<Func>,
    pub regexes: Vec<(Vec<u8>, Rc<Re>)>,
    pub global_names: Vec<String>,
    pub global_array: Vec<bool>,
    pub nranges: usize,
    pub uses_rt: bool,
    pub uses_procinfo: bool,
    /// A pattern in it asks for a CR.
    pub wants_cr: bool,
}

// Special variable slots (fixed).
pub const NR: u32 = 0;
pub const FNR: u32 = 1;
pub const NF: u32 = 2;
pub const FS: u32 = 3;
pub const OFS: u32 = 4;
pub const ORS: u32 = 5;
pub const RS: u32 = 6;
pub const FILENAME: u32 = 7;
pub const SUBSEP: u32 = 8;
pub const RSTART: u32 = 9;
pub const RLENGTH: u32 = 10;
pub const CONVFMT: u32 = 11;
pub const OFMT: u32 = 12;
pub const ENVIRON: u32 = 13;
pub const ARGC: u32 = 14;
pub const ARGV: u32 = 15;
pub const IGNORECASE: u32 = 16;
pub const RT: u32 = 17;
pub const PROCINFO: u32 = 18;
pub const NSPECIAL: u32 = 19;

pub const SPECIAL_NAMES: [&str; NSPECIAL as usize] = [
    "NR", "FNR", "NF", "FS", "OFS", "ORS", "RS", "FILENAME", "SUBSEP", "RSTART", "RLENGTH", "CONVFMT", "OFMT",
    "ENVIRON", "ARGC", "ARGV", "IGNORECASE", "RT", "PROCINFO",
];

pub fn special_is_array(slot: u32) -> bool {
    matches!(slot, ENVIRON | ARGV | PROCINFO)
}
