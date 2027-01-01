//! One conversation with a client: what to send after each check.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufWriter, Write},
    time::{Duration, Instant},
};

use autoport_proto::{Message, OpenPort, ProgramName, ProtocolVersion};
use thiserror::Error;

use crate::{
    netlink::{Listener, ScanError},
    ports::{self, Ports},
};

/// A message that cannot be delivered is what ends an abandoned session. With default kernel
/// settings that takes up to 17 minutes, and this interval comes on top.
const ALIVE_INTERVAL: Duration = Duration::from_secs(60);
/// Checks can fail now and then, but not many times in a row.
const MAX_FAILED_CHECKS: u32 = 10;

#[derive(Debug, Error)]
pub(crate) enum SessionError {
    #[error("could not send to the client")]
    Output(#[source] io::Error),
    #[error("could not wait for the client")]
    Wait(#[from] io::Error),
    #[error("could not find open ports after {MAX_FAILED_CHECKS} attempts")]
    Scan(#[source] ScanError),
}

pub(crate) struct Session<W> {
    output: W,
    uid: u32,
    /// The ports the client knows about. `None` until the first successful check.
    reported: Option<Ports>,
    failed_checks: u32,
    last_sent: Instant,
}

impl<W: Write> Session<W> {
    /// Sends the version.
    pub(crate) fn start(output: W, uid: u32, now: Instant) -> Result<Self, SessionError> {
        let mut session = Self {
            output,
            uid,
            reported: None,
            failed_checks: 0,
            last_sent: now,
        };
        session.send(&[Message::Hello(ProtocolVersion::CURRENT)], now)?;
        Ok(session)
    }

    /// Sends what changed according to the newest check.
    ///
    /// A failed check changes nothing, until there are too many in a row. `find_names` is only
    /// called for ports that are new.
    pub(crate) fn update(
        &mut self,
        check: Result<Vec<Listener>, ScanError>,
        find_names: impl FnOnce(&BTreeSet<u32>) -> BTreeMap<u32, ProgramName>,
        now: Instant,
    ) -> Result<(), SessionError> {
        let mut messages = Vec::new();
        match check {
            Ok(listeners) => {
                self.failed_checks = 0;
                let current = ports::reachable(&listeners, self.uid);
                let first = self.reported.is_none();
                let before = self.reported.take().unwrap_or_default();
                messages = describe_changes(&before, &current, find_names);
                if first {
                    messages.push(Message::Ready);
                }
                self.reported = Some(current);
            }
            Err(error) => {
                self.failed_checks += 1;
                if self.failed_checks >= MAX_FAILED_CHECKS {
                    return Err(SessionError::Scan(error));
                }
            }
        }
        if messages.is_empty() && now.duration_since(self.last_sent) >= ALIVE_INTERVAL {
            messages.push(Message::Alive);
        }
        self.send(&messages, now)
    }

    fn send(&mut self, messages: &[Message], now: Instant) -> Result<(), SessionError> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut output = BufWriter::new(&mut self.output);
        messages
            .iter()
            .try_for_each(|message| writeln!(output, "{message}"))
            .and_then(|()| output.flush())
            .map_err(SessionError::Output)?;
        drop(output);
        self.last_sent = now;
        Ok(())
    }
}

fn describe_changes(
    before: &Ports,
    after: &Ports,
    find_names: impl FnOnce(&BTreeSet<u32>) -> BTreeMap<u32, ProgramName>,
) -> Vec<Message> {
    let changes = ports::changes(before, after);
    let mut names = if changes.opened.is_empty() {
        BTreeMap::new()
    } else {
        find_names(
            &changes
                .opened
                .iter()
                .map(|(_, socket)| socket.inode)
                .collect(),
        )
    };
    let closed = changes.closed.into_iter().map(Message::Close);
    let opened = changes.opened.into_iter().map(|(port, socket)| {
        Message::Open(OpenPort {
            port,
            address: socket.address,
            program: names.remove(&socket.inode),
        })
    });
    closed.chain(opened).collect()
}

#[cfg(test)]
mod tests {
    use autoport_proto::ServerPort;

    use super::*;

    const ME: u32 = 1000;

    struct Test {
        session: Session<Vec<u8>>,
        start: Instant,
    }

    impl Test {
        fn new() -> Self {
            let start = Instant::now();
            let session = Session::start(Vec::new(), ME, start).unwrap();
            let mut test = Self { session, start };
            assert_eq!(test.sent(), "autoport 1\n");
            test
        }

        fn sent(&mut self) -> String {
            String::from_utf8(std::mem::take(&mut self.session.output)).unwrap()
        }

        /// Runs a check that finds `(port, inode)` pairs, and returns what was sent.
        fn check(&mut self, seconds: u64, found: &[(u16, u32)]) -> String {
            let listeners = found
                .iter()
                .map(|&(port, inode)| Listener {
                    port: ServerPort::new(port).unwrap(),
                    address: "127.0.0.1".parse().unwrap(),
                    uid: ME,
                    inode,
                })
                .collect();
            let now = self.start + Duration::from_secs(seconds);
            let name = |inodes: &BTreeSet<u32>| {
                let even = inodes.iter().filter(|inode| *inode % 2 == 0);
                even.map(|inode| (*inode, "node".parse().unwrap()))
                    .collect()
            };
            self.session.update(Ok(listeners), name, now).unwrap();
            self.sent()
        }

        fn fail(&mut self) -> Result<(), SessionError> {
            let no_names = |_: &BTreeSet<u32>| unreachable!("names are not needed");
            self.session
                .update(Err(ScanError::Interrupted), no_names, self.start)
        }
    }

    #[test]
    fn sends_the_full_list_and_then_only_changes() {
        let mut test = Test::new();
        assert_eq!(
            test.check(0, &[(5173, 2), (8080, 3)]),
            "open 5173 v4 node\nopen 8080 v4 -\nready\n"
        );
        assert_eq!(test.check(1, &[(5173, 2), (8080, 3)]), "");
        assert_eq!(
            test.check(2, &[(3000, 4), (8080, 3)]),
            "close 5173\nopen 3000 v4 node\n"
        );
    }

    #[test]
    fn an_empty_list_is_also_complete() {
        assert_eq!(Test::new().check(0, &[]), "ready\n");
    }

    #[test]
    fn announces_a_port_taken_over_by_another_program() {
        let mut test = Test::new();
        test.check(0, &[(5173, 3)]);
        assert_eq!(test.check(1, &[(5173, 2)]), "open 5173 v4 node\n");
    }

    #[test]
    fn sends_alive_only_after_a_quiet_minute() {
        let mut test = Test::new();
        test.check(0, &[]);
        assert_eq!(test.check(59, &[]), "");
        assert_eq!(test.check(60, &[]), "alive\n");
        assert_eq!(test.check(100, &[(5173, 2)]), "open 5173 v4 node\n");
        assert_eq!(test.check(159, &[(5173, 2)]), "");
        assert_eq!(test.check(160, &[(5173, 2)]), "alive\n");
    }

    #[test]
    fn failed_checks_do_not_close_ports() {
        let mut test = Test::new();
        for _ in 1..MAX_FAILED_CHECKS {
            test.fail().unwrap();
        }
        assert_eq!(test.sent(), "");
        assert_eq!(test.check(1, &[(5173, 2)]), "open 5173 v4 node\nready\n");

        for _ in 1..MAX_FAILED_CHECKS {
            test.fail().unwrap();
        }
        assert_eq!(test.check(2, &[(5173, 2)]), "");
    }

    #[test]
    fn gives_up_when_checks_keep_failing() {
        let mut test = Test::new();
        for _ in 1..MAX_FAILED_CHECKS {
            test.fail().unwrap();
        }
        assert!(matches!(test.fail(), Err(SessionError::Scan(_))));
    }
}
