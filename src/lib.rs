//! Freehand: an agent harness with one ReAct loop and one bash tool. A Rust port of the Python Freehand.
#![recursion_limit = "256"]

pub mod cli;
pub mod pyjson;
pub mod render;
pub mod repl;
pub mod runtime;
pub mod session;
pub mod util;
