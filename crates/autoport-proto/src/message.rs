//! The messages and the values inside them.

use std::{fmt, net::IpAddr, net::Ipv4Addr, net::Ipv6Addr, num::NonZeroU16, str::FromStr};

use thiserror::Error;

/// A TCP port on the server. Never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerPort(NonZeroU16);

impl ServerPort {
    /// Creates a server port, or `None` for port 0.
    #[must_use]
    pub const fn new(port: u16) -> Option<Self> {
        match NonZeroU16::new(port) {
            Some(port) => Some(Self(port)),
            None => None,
        }
    }

    /// The port number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

impl fmt::Display for ServerPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for ServerPort {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_decimal(text)
            .and_then(|number| u16::try_from(number).ok())
            .and_then(Self::new)
            .ok_or(ParseError::InvalidPort)
    }
}

/// The server loopback address through which a port can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Loopback {
    /// `127.0.0.1`
    V4,
    /// `::1`
    V6,
}

impl Loopback {
    /// The address to connect to.
    #[must_use]
    pub const fn ip(self) -> IpAddr {
        match self {
            Self::V4 => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Self::V6 => IpAddr::V6(Ipv6Addr::LOCALHOST),
        }
    }
}

impl fmt::Display for Loopback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::V4 => "v4",
            Self::V6 => "v6",
        })
    }
}

impl FromStr for Loopback {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "v4" => Ok(Self::V4),
            "v6" => Ok(Self::V6),
            _ => Err(ParseError::InvalidAddress),
        }
    }
}

/// A program name that is safe to display: 1 to 32 characters from `A-Z a-z 0-9 . _ + -`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProgramName(String);

impl ProgramName {
    /// The longest accepted name.
    pub const MAX_LEN: usize = 32;

    /// How an unknown name is written in the protocol.
    const UNKNOWN: &str = "-";

    /// Makes a name from untrusted text by replacing unsafe characters and cutting the length.
    ///
    /// Returns `None` if nothing readable is left.
    #[must_use]
    pub fn sanitize(text: &str) -> Option<Self> {
        let name: String = text
            .chars()
            .take(Self::MAX_LEN)
            .map(|c| if Self::allows(c) { c } else { '_' })
            .collect();
        name.contains(|c: char| c.is_ascii_alphanumeric())
            .then_some(Self(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn allows(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
    }
}

impl fmt::Display for ProgramName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ProgramName {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let valid = (1..=Self::MAX_LEN).contains(&text.len())
            && text != Self::UNKNOWN
            && text.chars().all(Self::allows);
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(ParseError::InvalidProgramName)
        }
    }
}

/// The version announced in the agent's first line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProtocolVersion(u32);

impl ProtocolVersion {
    /// The version implemented by this crate.
    pub const CURRENT: Self = Self(1);
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A port that is open on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPort {
    /// The port number.
    pub port: ServerPort,
    /// Where on the server the port can be reached.
    pub address: Loopback,
    /// The program that listens on it, if known.
    pub program: Option<ProgramName>,
}

/// One protocol message. Its [`Display`](fmt::Display) form is the line to send, without a
/// newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Always the first message.
    Hello(ProtocolVersion),
    /// A port opened, or its address or program changed.
    Open(OpenPort),
    /// A port closed.
    Close(ServerPort),
    /// The first full list is complete.
    Ready,
    /// Nothing changed; sent so that a dead connection is noticed.
    Alive,
}

impl Message {
    /// Parses one line. Returns `Ok(None)` for a message type this version does not know.
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] if a known message type is malformed.
    pub fn parse(line: &[u8]) -> Result<Option<Self>, ParseError> {
        let line = str::from_utf8(line).map_err(|_| ParseError::UnexpectedCharacter)?;
        if line.chars().any(char::is_control) {
            return Err(ParseError::UnexpectedCharacter);
        }

        let mut fields = line.split(' ');
        let message = match fields.next().unwrap_or_default() {
            "" => return Err(ParseError::Empty),
            "autoport" => {
                let version = parse_decimal(field(&mut fields)?);
                Self::Hello(ProtocolVersion(version.ok_or(ParseError::InvalidVersion)?))
            }
            "open" => Self::Open(OpenPort {
                port: field(&mut fields)?.parse()?,
                address: field(&mut fields)?.parse()?,
                program: match field(&mut fields)? {
                    ProgramName::UNKNOWN => None,
                    name => Some(name.parse()?),
                },
            }),
            "close" => Self::Close(field(&mut fields)?.parse()?),
            "ready" => Self::Ready,
            "alive" => Self::Alive,
            _ => return Ok(None),
        };
        match fields.next() {
            None => Ok(Some(message)),
            Some(_) => Err(ParseError::ExtraField),
        }
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hello(version) => write!(f, "autoport {version}"),
            Self::Open(OpenPort {
                port,
                address,
                program,
            }) => {
                let program = program
                    .as_ref()
                    .map_or(ProgramName::UNKNOWN, ProgramName::as_str);
                write!(f, "open {port} {address} {program}")
            }
            Self::Close(port) => write!(f, "close {port}"),
            Self::Ready => f.write_str("ready"),
            Self::Alive => f.write_str("alive"),
        }
    }
}

/// Why a line is not a valid message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ParseError {
    /// The line has no content.
    #[error("the line is empty")]
    Empty,
    /// The line is longer than [`MAX_LINE_BYTES`](crate::MAX_LINE_BYTES).
    #[error("the line is too long")]
    LineTooLong,
    /// The line is not UTF-8, or contains control characters.
    #[error("the line contains unexpected characters")]
    UnexpectedCharacter,
    /// A required field is absent.
    #[error("a field is missing")]
    MissingField,
    /// There is text after the last field.
    #[error("there are too many fields")]
    ExtraField,
    /// The protocol version is not a number.
    #[error("the protocol version is not a number")]
    InvalidVersion,
    /// The port is not a number from 1 to 65535.
    #[error("the port is not a number from 1 to 65535")]
    InvalidPort,
    /// The address is neither `v4` nor `v6`.
    #[error("the address is neither v4 nor v6")]
    InvalidAddress,
    /// The program name is too long or has characters that are not allowed.
    #[error("the program name is not valid")]
    InvalidProgramName,
    /// A second version line arrived.
    #[error("the version was sent again")]
    RepeatedVersion,
}

fn field<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Result<&'a str, ParseError> {
    fields.next().ok_or(ParseError::MissingField)
}

/// Parses plain digits only. The standard parser would also accept a leading `+`.
fn parse_decimal(text: &str) -> Option<u32> {
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(port: u16, address: Loopback, program: Option<&str>) -> Message {
        Message::Open(OpenPort {
            port: ServerPort::new(port).unwrap(),
            address,
            program: program.map(|name| name.parse().unwrap()),
        })
    }

    #[test]
    fn every_message_survives_a_round_trip() {
        let cases = [
            (Message::Hello(ProtocolVersion::CURRENT), "autoport 1"),
            (open(5173, Loopback::V4, Some("node")), "open 5173 v4 node"),
            (open(1, Loopback::V6, None), "open 1 v6 -"),
            (
                open(65535, Loopback::V4, Some("python3.12")),
                "open 65535 v4 python3.12",
            ),
            (Message::Close(ServerPort::new(8080).unwrap()), "close 8080"),
            (Message::Ready, "ready"),
            (Message::Alive, "alive"),
        ];
        for (message, line) in cases {
            assert_eq!(message.to_string(), line);
            assert_eq!(Message::parse(line.as_bytes()), Ok(Some(message)));
        }
    }

    #[test]
    fn rejects_malformed_lines() {
        use ParseError as E;
        let long_name = format!("open 5173 v4 {}", "n".repeat(33));
        let cases: &[(&[u8], ParseError)] = &[
            (b"", E::Empty),
            (b" ready", E::Empty),
            (b"autoport", E::MissingField),
            (b"autoport one", E::InvalidVersion),
            (b"autoport 4294967296", E::InvalidVersion),
            (b"open", E::MissingField),
            (b"open 5173", E::MissingField),
            (b"open 5173 v4", E::MissingField),
            (b"open 5173 v4 node extra", E::ExtraField),
            (b"open  5173 v4 node", E::InvalidPort),
            (b"open 0 v4 node", E::InvalidPort),
            (b"open 65536 v4 node", E::InvalidPort),
            (b"open 99999999999999999999 v4 node", E::InvalidPort),
            (b"open -1 v4 node", E::InvalidPort),
            (b"open +80 v4 node", E::InvalidPort),
            (b"open 0x50 v4 node", E::InvalidPort),
            (b"open 5173 127.0.0.1 node", E::InvalidAddress),
            (b"open 5173 v4 $(reboot)", E::InvalidProgramName),
            (b"open 5173 v4 ", E::InvalidProgramName),
            (long_name.as_bytes(), E::InvalidProgramName),
            (b"close", E::MissingField),
            (b"close 51 73", E::ExtraField),
            (b"ready now", E::ExtraField),
            (b"ready\r", E::UnexpectedCharacter),
            (b"open 5173 v4 \x1b[2Jnode", E::UnexpectedCharacter),
            (b"open\x005173", E::UnexpectedCharacter),
            (b"open 5173 v4 \xff", E::UnexpectedCharacter),
        ];
        for (line, error) in cases {
            assert_eq!(Message::parse(line), Err(*error), "{}", line.escape_ascii());
        }
    }

    #[test]
    fn ignores_unknown_message_types() {
        assert_eq!(Message::parse(b"cpu 12 percent"), Ok(None));
    }

    #[test]
    fn sanitized_names_are_always_valid() {
        let cases = [
            ("node", Some("node")),
            ("my app\n", Some("my_app_")),
            ("\u{1b}[31mred", Some("__31mred")),
            ("-", None),
            ("", None),
            ("日本", None),
        ];
        for (raw, expected) in cases {
            let name = ProgramName::sanitize(raw);
            assert_eq!(name.as_ref().map(ProgramName::as_str), expected, "{raw:?}");
        }
        let long = ProgramName::sanitize(&"é1".repeat(100)).unwrap();
        assert_eq!(long.as_str().parse(), Ok(long));
    }
}
