//! Reading a whole agent session: the version first, then events.

use std::io::{self, BufRead};

use thiserror::Error;

use crate::{Line, LineReader, Message, OpenPort, ParseError, ProtocolVersion, ServerPort};

/// Something the agent reported after its version line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A port opened, or its address or program changed.
    Opened(OpenPort),
    /// A port closed.
    Closed(ServerPort),
    /// The first full list is complete.
    Ready,
    /// The agent is still there.
    Alive,
    /// A line was not valid. It can be logged and ignored.
    Malformed(ParseError),
}

/// Why a session cannot be used.
#[derive(Debug, Error)]
pub enum StreamError {
    /// Reading failed.
    #[error("could not read from the agent")]
    Read(#[from] io::Error),
    /// The first line was not a version line.
    #[error(
        "expected the autoport agent, but the server sent \"{received}\". \
         Check that the shell startup files on the server print nothing"
    )]
    NotAnAgent {
        /// The start of the line, escaped so that it is safe to display.
        received: String,
    },
    /// The agent is newer than this client.
    #[error(
        "the agent uses protocol {0}, but this client only knows {current}. Update the client",
        current = ProtocolVersion::CURRENT
    )]
    ClientTooOld(ProtocolVersion),
    /// The agent is older than this client.
    #[error(
        "the agent uses protocol {0}, but this client needs {current}. \
         Update autoport-agent on the server",
        current = ProtocolVersion::CURRENT
    )]
    AgentTooOld(ProtocolVersion),
}

/// The events of one agent session whose version has been accepted.
#[derive(Debug)]
pub struct AgentStream<R> {
    lines: LineReader<R>,
}

impl<R: BufRead> AgentStream<R> {
    /// Reads the version line. Returns `None` if the input ended before it.
    ///
    /// # Errors
    ///
    /// Returns a [`StreamError`] if reading fails, or if the first line is not a supported
    /// version.
    pub fn open(input: R) -> Result<Option<Self>, StreamError> {
        let mut lines = LineReader::new(input);
        let Some(line) = lines.next_line()? else {
            return Ok(None);
        };
        let version = match &line {
            Line::Complete(bytes) => match Message::parse(bytes) {
                Ok(Some(Message::Hello(version))) => version,
                _ => return Err(not_an_agent(bytes)),
            },
            Line::TooLong => return Err(not_an_agent(b"(a very long line)")),
        };
        match version.cmp(&ProtocolVersion::CURRENT) {
            std::cmp::Ordering::Equal => Ok(Some(Self { lines })),
            std::cmp::Ordering::Greater => Err(StreamError::ClientTooOld(version)),
            std::cmp::Ordering::Less => Err(StreamError::AgentTooOld(version)),
        }
    }

    /// Returns the next event, or `None` when the session ended.
    ///
    /// # Errors
    ///
    /// Returns any error of the underlying reader.
    pub fn next_event(&mut self) -> io::Result<Option<Event>> {
        while let Some(line) = self.lines.next_line()? {
            let parsed = match line {
                Line::Complete(bytes) => Message::parse(&bytes),
                Line::TooLong => Err(ParseError::LineTooLong),
            };
            return Ok(Some(match parsed {
                Ok(None) => continue,
                Ok(Some(Message::Open(port))) => Event::Opened(port),
                Ok(Some(Message::Close(port))) => Event::Closed(port),
                Ok(Some(Message::Ready)) => Event::Ready,
                Ok(Some(Message::Alive)) => Event::Alive,
                Ok(Some(Message::Hello(_))) => Event::Malformed(ParseError::RepeatedVersion),
                Err(error) => Event::Malformed(error),
            }));
        }
        Ok(None)
    }
}

fn not_an_agent(line: &[u8]) -> StreamError {
    const SHOWN: usize = 60;
    StreamError::NotAnAgent {
        received: line
            .iter()
            .take(SHOWN)
            .copied()
            .flat_map(std::ascii::escape_default)
            .map(char::from)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(input: &str) -> Vec<Event> {
        let mut stream = AgentStream::open(input.as_bytes()).unwrap().unwrap();
        std::iter::from_fn(|| stream.next_event().unwrap()).collect()
    }

    fn open_error(input: &[u8]) -> StreamError {
        AgentStream::open(input).unwrap_err()
    }

    #[test]
    fn reads_a_session() {
        let close = Event::Closed(ServerPort::new(5173).unwrap());
        assert_eq!(
            events("autoport 1\nready\nfuture thing\nalive\nclose 5173\n"),
            [Event::Ready, Event::Alive, close]
        );
    }

    #[test]
    fn bad_lines_do_not_end_the_session() {
        let long = "x".repeat(100_000);
        assert_eq!(
            events(&format!(
                "autoport 1\nopen 0 v4 -\n{long}\nautoport 1\nready\n"
            )),
            [
                Event::Malformed(ParseError::InvalidPort),
                Event::Malformed(ParseError::LineTooLong),
                Event::Malformed(ParseError::RepeatedVersion),
                Event::Ready,
            ]
        );
    }

    #[test]
    fn says_which_part_to_update() {
        assert!(matches!(
            open_error(b"autoport 2\n"),
            StreamError::ClientTooOld(_)
        ));
        assert!(matches!(
            open_error(b"autoport 0\n"),
            StreamError::AgentTooOld(_)
        ));
    }

    #[test]
    fn shell_output_before_the_version_is_shown_safely() {
        let error = open_error(b"\x1b[2JWelcome!\nautoport 1\n");
        assert!(matches!(
            &error,
            StreamError::NotAnAgent { received } if received == r"\x1b[2JWelcome!"
        ));
        assert!(matches!(
            open_error(&[b"ready\n".as_slice(), b"autoport 1\n"].concat()),
            StreamError::NotAnAgent { .. }
        ));
    }

    #[test]
    fn an_empty_session_is_not_an_error() {
        assert!(AgentStream::open(b"".as_slice()).unwrap().is_none());
        assert!(AgentStream::open(b"autopo".as_slice()).unwrap().is_none());
    }
}
