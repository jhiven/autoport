//! The text protocol spoken by the autoport agent.
//!
//! `docs/protocol.md` is the specification; this crate implements it. Everything received from
//! the agent is checked here, once, and is represented by types that cannot hold invalid values.

mod line;
mod message;
mod stream;

pub use line::{Line, LineReader, MAX_LINE_BYTES};
pub use message::{
    Loopback, Message, OpenPort, ParseError, ProgramName, ProtocolVersion, ServerPort,
};
pub use stream::{AgentStream, Event, StreamError};
