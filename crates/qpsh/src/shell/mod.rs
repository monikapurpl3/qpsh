//! The POSIX shell language: parser, expansion, execution, builtins.

pub mod arith;
pub mod ast;
pub mod builtins;
pub mod exec;
pub mod expand;
pub mod io;
pub mod lookup;
pub mod parser;
pub mod vars;
