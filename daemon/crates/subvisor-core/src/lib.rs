//! Agent supervisor, lifecycle FSM, event bus and approval broker.

pub mod approvals;
pub mod bus;
mod ctx;
pub mod fsm;
mod holds;
pub mod hooks;
pub mod ide_context;
mod procscan;
pub mod redact;
pub mod subagents;
pub mod supervisor;
pub mod terminal;

pub use ctx::RequestCtx;
