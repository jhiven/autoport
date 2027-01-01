//! Asks the kernel for listening TCP sockets, through the `sock_diag` netlink interface.
//!
//! See `sock_diag(7)` and `netlink(7)` for the message layouts. The request is the older
//! `TCPDIAG_GETSOCK`, because it returns IPv4 and IPv6 together. The kernel walks its whole table of
//! listening sockets for each request, and that is nearly all the work of the agent.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::OwnedFd,
    time::Duration,
};

use autoport_proto::ServerPort;
use rustix::{
    io::Errno,
    net::{
        AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType,
        netlink::{self, SocketAddrNetlink},
        recv, sendto, socket_with,
        sockopt::{Timeout, set_socket_timeout},
    },
};
use thiserror::Error;

/// A listening TCP socket of any user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Listener {
    pub(crate) port: ServerPort,
    pub(crate) address: IpAddr,
    pub(crate) uid: u32,
    /// Identifies the socket, also under `/proc/<pid>/fd`.
    pub(crate) inode: u32,
}

/// Why a check failed. A failed check says nothing about which ports are open.
#[derive(Debug, Error)]
pub(crate) enum ScanError {
    #[error("the kernel query for listening sockets failed")]
    Kernel(#[from] io::Error),
    #[error("the list of sockets changed while the kernel was sending it")]
    Interrupted,
    #[error("the kernel sent a reply that could not be read")]
    BadReply,
}

impl From<Errno> for ScanError {
    fn from(error: Errno) -> Self {
        Self::Kernel(error.into())
    }
}

const MESSAGE_HEADER: usize = 16;
const REQUEST: usize = MESSAGE_HEADER + 60;
/// The kernel never sends a larger part of a list at once.
const RECEIVE_BUFFER: usize = 32 * 1024;
/// Replies are immediate. This only guards against waiting forever for one that never comes.
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

const TYPE_ERROR: u16 = 2;
const TYPE_DONE: u16 = 3;
const TYPE_TCPDIAG_GETSOCK: u16 = 18;
const FLAG_REQUEST: u16 = 0x1;
const FLAG_DUMP: u16 = 0x300;
const FLAG_DUMP_INTERRUPTED: u16 = 0x10;

const FAMILY_V4: u8 = 2;
const FAMILY_V6: u8 = 10;
const STATE_LISTEN: u32 = 1 << 10;

/// Finds listening sockets. Keeps its socket and buffer, because it is used twice a second.
pub(crate) struct Scanner {
    socket: Option<OwnedFd>,
    buffer: Vec<u8>,
}

impl Scanner {
    pub(crate) fn new() -> Self {
        Self {
            socket: None,
            buffer: vec![0; RECEIVE_BUFFER],
        }
    }

    /// Returns every listening TCP socket, IPv4 and IPv6.
    pub(crate) fn tcp_listeners(&mut self) -> Result<Vec<Listener>, ScanError> {
        let socket = match self.socket.take() {
            Some(socket) => socket,
            None => connect()?,
        };
        let listeners = query(&socket, &mut self.buffer)?;
        // After an error the rest of a reply may still arrive, so only a good socket is kept.
        self.socket = Some(socket);
        Ok(listeners)
    }
}

fn connect() -> Result<OwnedFd, ScanError> {
    let socket = socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC,
        Some(netlink::SOCK_DIAG),
    )?;
    set_socket_timeout(&socket, Timeout::Recv, Some(REPLY_TIMEOUT))?;
    Ok(socket)
}

fn query(socket: &OwnedFd, buffer: &mut [u8]) -> Result<Vec<Listener>, ScanError> {
    let kernel = SocketAddrNetlink::new(0, 0);
    sendto(socket, &request(), SendFlags::empty(), &kernel)?;
    let mut listeners = Vec::new();
    loop {
        // With TRUNC the full length is returned, even if it did not fit.
        let (_, length) = recv(socket, &mut *buffer, RecvFlags::TRUNC)?;
        let reply = buffer.get(..length).ok_or(ScanError::BadReply)?;
        if read_reply(reply, &mut listeners)? == Progress::Done {
            return Ok(listeners);
        }
    }
}

fn request() -> Vec<u8> {
    let length = u32::try_from(REQUEST).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(REQUEST);
    bytes.extend(length.to_ne_bytes());
    bytes.extend(TYPE_TCPDIAG_GETSOCK.to_ne_bytes());
    bytes.extend((FLAG_REQUEST | FLAG_DUMP).to_ne_bytes());
    // Everything up to the states stays zero: no filter on family, addresses or ports.
    bytes.resize(MESSAGE_HEADER + 52, 0);
    bytes.extend(STATE_LISTEN.to_ne_bytes());
    bytes.resize(REQUEST, 0);
    bytes
}

#[derive(Debug, PartialEq, Eq)]
enum Progress {
    More,
    Done,
}

/// Reads one datagram, which holds one or more messages.
fn read_reply(mut bytes: &[u8], listeners: &mut Vec<Listener>) -> Result<Progress, ScanError> {
    while !bytes.is_empty() {
        let length = usize::try_from(u32_at(bytes, 0)?).map_err(|_| ScanError::BadReply)?;
        let kind = u16_at(bytes, 4)?;
        let flags = u16_at(bytes, 6)?;
        let body = bytes
            .get(MESSAGE_HEADER..length)
            .ok_or(ScanError::BadReply)?;

        if flags & FLAG_DUMP_INTERRUPTED != 0 {
            return Err(ScanError::Interrupted);
        }
        match kind {
            TYPE_ERROR => return Err(kernel_error(body)?),
            TYPE_DONE if body.len() >= 4 && u32_at(body, 0)? != 0 => {
                return Err(kernel_error(body)?);
            }
            TYPE_DONE => return Ok(Progress::Done),
            TYPE_TCPDIAG_GETSOCK => listeners.extend(read_listener(body)?),
            _ => {}
        }
        // Messages are aligned to 4 bytes; the padding of the last one may be absent.
        bytes = bytes.get(length.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(Progress::More)
}

/// Reads an `inet_diag_msg`. Returns `None` for port 0, which is not a real listener.
fn read_listener(body: &[u8]) -> Result<Option<Listener>, ScanError> {
    let port = u16::from_be_bytes(array_at(body, 4)?);
    let address = match array_at(body, 0)? {
        [FAMILY_V4] => Ipv4Addr::from(array_at::<4>(body, 8)?).into(),
        [FAMILY_V6] => Ipv6Addr::from(array_at::<16>(body, 8)?).into(),
        _ => return Err(ScanError::BadReply),
    };
    let uid = u32_at(body, 64)?;
    let inode = u32_at(body, 68)?;
    Ok(ServerPort::new(port).map(|port| Listener {
        port,
        address,
        uid,
        inode,
    }))
}

/// Errors are sent as a negative `errno`.
fn kernel_error(body: &[u8]) -> Result<ScanError, ScanError> {
    let code = i32::from_ne_bytes(array_at(body, 0)?);
    Ok(io::Error::from_raw_os_error(code.saturating_neg()).into())
}

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], ScanError> {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .copied()
        .ok_or(ScanError::BadReply)
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, ScanError> {
    array_at(bytes, offset).map(u16::from_ne_bytes)
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, ScanError> {
    array_at(bytes, offset).map(u32::from_ne_bytes)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    fn message(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
        let length = u32::try_from(MESSAGE_HEADER + body.len()).unwrap();
        let mut bytes = length.to_ne_bytes().to_vec();
        bytes.extend(kind.to_ne_bytes());
        bytes.extend(flags.to_ne_bytes());
        bytes.extend([0; 8]);
        bytes.extend(body);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes
    }

    fn socket(port: u16, address: IpAddr, uid: u32, inode: u32) -> Vec<u8> {
        let mut body = vec![0; 72];
        body[4..6].copy_from_slice(&port.to_be_bytes());
        match address {
            IpAddr::V4(ip) => {
                body[0] = FAMILY_V4;
                body[8..12].copy_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                body[0] = FAMILY_V6;
                body[8..24].copy_from_slice(&ip.octets());
            }
        }
        body[64..68].copy_from_slice(&uid.to_ne_bytes());
        body[68..72].copy_from_slice(&inode.to_ne_bytes());
        body
    }

    fn read(bytes: &[u8]) -> Result<(Progress, Vec<Listener>), ScanError> {
        let mut listeners = Vec::new();
        read_reply(bytes, &mut listeners).map(|progress| (progress, listeners))
    }

    #[test]
    fn reads_several_sockets_and_the_end() {
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let v4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let mut reply = message(TYPE_TCPDIAG_GETSOCK, 2, &socket(5173, v6, 1000, 42));
        reply.extend(message(TYPE_TCPDIAG_GETSOCK, 2, &socket(8080, v4, 0, 43)));
        reply.extend(message(3, 2, &[0; 4]));

        let (progress, listeners) = read(&reply).unwrap();
        assert_eq!(progress, Progress::Done);
        let expected =
            [(5173, v6, 1000, 42), (8080, v4, 0, 43)].map(|(port, address, uid, inode)| Listener {
                port: ServerPort::new(port).unwrap(),
                address,
                uid,
                inode,
            });
        assert_eq!(listeners, expected);
    }

    #[test]
    fn a_reply_without_an_end_has_more_to_come() {
        let v4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let reply = message(TYPE_TCPDIAG_GETSOCK, 2, &socket(80, v4, 0, 1));
        assert_eq!(read(&reply).unwrap().0, Progress::More);
    }

    #[test]
    fn an_interrupted_list_is_a_failed_check() {
        let reply = message(3, FLAG_DUMP_INTERRUPTED, &[0; 4]);
        assert!(matches!(read(&reply), Err(ScanError::Interrupted)));
    }

    #[test]
    fn kernel_errors_are_kept() {
        for kind in [TYPE_ERROR, TYPE_DONE] {
            let reply = message(kind, 0, &(-13_i32).to_ne_bytes());
            let Err(ScanError::Kernel(error)) = read(&reply) else {
                panic!("expected a kernel error");
            };
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn every_truncated_reply_is_rejected() {
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let reply = message(TYPE_TCPDIAG_GETSOCK, 2, &socket(5173, v4, 1000, 42));
        for length in 1..reply.len() {
            assert!(read(&reply[..length]).is_err(), "{length}");
        }
        // A message that claims to be shorter than its own header must not loop forever.
        assert!(read(&[0; 64]).is_err());
    }

    #[test]
    fn finds_real_sockets() {
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let v6 = TcpListener::bind("[::1]:0").unwrap();
        let uid = rustix::process::getuid().as_raw();

        let mut scanner = Scanner::new();
        scanner.tcp_listeners().unwrap();
        let found = scanner.tcp_listeners().unwrap();
        for listener in [v4, v6] {
            let address = listener.local_addr().unwrap();
            assert!(
                found.iter().any(|found| found.port.get() == address.port()
                    && found.address == address.ip()
                    && found.uid == uid),
                "{address} was not found"
            );
        }
    }
}
