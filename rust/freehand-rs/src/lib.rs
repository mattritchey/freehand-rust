//! freehand-rs: a Rust runtime and terminal UI for a Freehand-style agent.
//!
//! The three things Freehand shows its user — thinking, tool calls and a streaming answer —
//! over one `bash` tool. The transcript converters are the rust-anything port of
//! `src/freehand/runtime/providers.py`, gated against the Python original.

pub mod agent;
pub mod app;
pub mod client;
pub mod mock;
pub mod stream;
pub mod tools;
pub mod transcript;

pub use agent::{Agent, AgentEvent};
