//! Decides which listening sockets to report, and what changed since the last check.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use autoport_proto::{Loopback, ServerPort};

use crate::netlink::Listener;

/// The socket that represents an open port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Socket {
    pub(crate) address: Loopback,
    pub(crate) inode: u32,
}

/// The open ports of one user that can be reached through loopback.
pub(crate) type Ports = BTreeMap<ServerPort, Socket>;

/// Picks the ports to report: one socket for each port, preferring IPv4.
pub(crate) fn reachable(listeners: &[Listener], uid: u32) -> Ports {
    let mut ports = Ports::new();
    for listener in listeners.iter().filter(|listener| listener.uid == uid) {
        let Some(address) = loopback(listener.address) else {
            continue;
        };
        let socket = Socket {
            address,
            inode: listener.inode,
        };
        ports
            .entry(listener.port)
            .and_modify(|best| {
                if rank(socket) < rank(*best) {
                    *best = socket;
                }
            })
            .or_insert(socket);
    }
    ports
}

/// Several processes can share a port. The oldest socket wins, so that the choice is stable.
fn rank(socket: Socket) -> (bool, u32) {
    (socket.address == Loopback::V6, socket.inode)
}

/// The loopback address that reaches a socket bound to `address`, if there is one.
fn loopback(address: IpAddr) -> Option<Loopback> {
    match address {
        IpAddr::V4(Ipv4Addr::LOCALHOST | Ipv4Addr::UNSPECIFIED) => Some(Loopback::V4),
        IpAddr::V6(Ipv6Addr::LOCALHOST | Ipv6Addr::UNSPECIFIED) => Some(Loopback::V6),
        IpAddr::V4(_) => None,
        IpAddr::V6(address) => loopback(address.to_ipv4_mapped()?.into()),
    }
}

/// What changed between two checks.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub(crate) closed: Vec<ServerPort>,
    /// New ports, and ports that now belong to another socket.
    pub(crate) opened: Vec<(ServerPort, Socket)>,
}

pub(crate) fn changes(before: &Ports, after: &Ports) -> Changes {
    Changes {
        closed: before
            .keys()
            .filter(|port| !after.contains_key(port))
            .copied()
            .collect(),
        opened: after
            .iter()
            .filter(|(port, socket)| before.get(port) != Some(socket))
            .map(|(port, socket)| (*port, *socket))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1000;

    fn port(number: u16) -> ServerPort {
        ServerPort::new(number).unwrap()
    }

    fn listener(number: u16, address: &str, uid: u32, inode: u32) -> Listener {
        Listener {
            port: port(number),
            address: address.parse().unwrap(),
            uid,
            inode,
        }
    }

    fn socket(address: Loopback, inode: u32) -> Socket {
        Socket { address, inode }
    }

    #[test]
    fn reports_which_loopback_address_works() {
        let cases = [
            ("127.0.0.1", Some(Loopback::V4)),
            ("0.0.0.0", Some(Loopback::V4)),
            ("::1", Some(Loopback::V6)),
            ("::", Some(Loopback::V6)),
            ("::ffff:127.0.0.1", Some(Loopback::V4)),
            ("192.168.1.5", None),
            ("127.0.0.2", None),
            ("fe80::1", None),
        ];
        for (address, expected) in cases {
            let ports = reachable(&[listener(5173, address, ME, 1)], ME);
            let found = ports.get(&port(5173)).map(|socket| socket.address);
            assert_eq!(found, expected, "{address}");
        }
    }

    #[test]
    fn ignores_other_users() {
        let others = [
            listener(80, "0.0.0.0", 0, 1),
            listener(5432, "::1", 65534, 2),
        ];
        assert!(reachable(&others, ME).is_empty());
    }

    #[test]
    fn reports_a_port_on_both_addresses_once() {
        let mut both = [
            listener(5173, "::1", ME, 1),
            listener(5173, "127.0.0.1", ME, 3),
            listener(5173, "127.0.0.1", ME, 2),
        ];
        let expected = Ports::from([(port(5173), socket(Loopback::V4, 2))]);
        assert_eq!(reachable(&both, ME), expected);
        both.reverse();
        assert_eq!(reachable(&both, ME), expected);
    }

    #[test]
    fn finds_changes() {
        let kept = (port(1), socket(Loopback::V4, 1));
        let old = (port(2), socket(Loopback::V4, 2));
        let replaced = (port(3), socket(Loopback::V4, 3));
        let replacement = (port(3), socket(Loopback::V4, 30));
        let new = (port(4), socket(Loopback::V6, 4));

        let before = Ports::from([kept, old, replaced]);
        let after = Ports::from([kept, replacement, new]);
        assert_eq!(
            changes(&before, &after),
            Changes {
                closed: vec![port(2)],
                opened: vec![replacement, new],
            }
        );
        assert_eq!(changes(&after, &after), Changes::default());
    }
}
