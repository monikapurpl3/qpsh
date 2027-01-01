//! The POSIX shell language: parser, expansion, execution, builtins.

pub mod arith;
pub mod ast;
pub mod builtins;
pub mod complete;
pub mod exec;
pub mod expand;
pub mod histexp;
pub mod history;
pub mod input;
pub mod io;
pub mod gnuld;
pub mod lookup;
pub mod parser;
pub mod print;
pub mod vars;
