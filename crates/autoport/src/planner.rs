//! Decides what to forward. Knows nothing about SSH, the clock or files.
//!
//! The files in `scenarios/` at the top of the repository describe the expected behaviour.

#[cfg(test)]
mod scenarios;

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use autoport_proto::{Event, Loopback, OpenPort, ParseError, ProgramName, ServerPort};

use crate::config::{LocalPort, Rules};

/// Development servers often restart, so a closed port is kept for a moment.
const REMOVE_AFTER: Duration = Duration::from_secs(3);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);
/// What is added to a port number, in turn, until a free one is found.
const ALTERNATIVES: [u16; 4] = [0, 10_000, 20_000, 30_000];

/// Opens and closes forwards on a live connection.
pub(crate) trait Tunnel {
    fn open(&mut self, forward: Forward) -> Result<(), OpenError>;
    fn close(&mut self, forward: Forward);
}

/// From a port on this computer to a port on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Forward {
    pub(crate) local: LocalPort,
    pub(crate) address: Loopback,
    pub(crate) server: ServerPort,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// Another program on this computer uses the local port.
    Busy,
    /// Anything else, with an explanation.
    Failed(String),
}

/// Something the owner should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Report {
    Moved {
        server: ServerPort,
        local: LocalPort,
    },
    NoFreePort {
        server: ServerPort,
    },
    FixedPortBusy {
        server: ServerPort,
        local: LocalPort,
    },
    ForwardFailed {
        server: ServerPort,
        reason: String,
    },
    Malformed(ParseError),
}

/// A port with a local address, as shown to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub(crate) forward: Forward,
    pub(crate) program: Option<ProgramName>,
}

#[derive(Debug)]
struct Entry {
    address: Loopback,
    program: Option<ProgramName>,
    /// `None` if no local port could be used.
    local: Option<LocalPort>,
    state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Known from an earlier connection. The new list decides whether it stays.
    Unconfirmed,
    Open,
    Closing {
        remove_at: Instant,
    },
}

#[derive(Debug)]
pub(crate) struct Planner {
    rules: Rules,
    entries: BTreeMap<ServerPort, Entry>,
    retries: u32,
    malformed_reported: bool,
    reports: Vec<Report>,
}

impl Planner {
    pub(crate) fn new(rules: Rules) -> Self {
        Self {
            rules,
            entries: BTreeMap::new(),
            retries: 0,
            malformed_reported: false,
            reports: Vec::new(),
        }
    }

    /// Handles one event from the agent.
    pub(crate) fn handle(&mut self, event: Event, now: Instant, tunnel: &mut impl Tunnel) {
        match event {
            Event::Opened(port) if self.rules.wants(port.port) => self.opened(port, tunnel),
            Event::Closed(port) => {
                if let Some(entry) = self.entries.get_mut(&port)
                    && entry.state == State::Open
                {
                    let remove_at = now + REMOVE_AFTER;
                    entry.state = State::Closing { remove_at };
                }
            }
            Event::Ready => {
                self.retries = 0;
                // The connection is new, so there are no forwards to close for these.
                self.entries
                    .retain(|_, entry| entry.state != State::Unconfirmed);
            }
            Event::Malformed(error) if !self.malformed_reported => {
                self.malformed_reported = true;
                self.reports.push(Report::Malformed(error));
            }
            Event::Opened(_) | Event::Alive | Event::Malformed(_) => {}
        }
    }

    /// Removes the closed ports whose time is over.
    pub(crate) fn tick(&mut self, now: Instant, tunnel: &mut impl Tunnel) {
        let due = self.entries.extract_if(
            ..,
            |_, entry| matches!(entry.state, State::Closing { remove_at } if remove_at <= now),
        );
        for (server, entry) in due {
            if let Some(forward) = entry.forward(server) {
                tunnel.close(forward);
            }
        }
    }

    /// When [`tick`](Self::tick) is needed next, if at all.
    pub(crate) fn next_tick(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|entry| match entry.state {
                State::Closing { remove_at } => Some(remove_at),
                State::Unconfirmed | State::Open => None,
            })
            .min()
    }

    /// Handles the end of a connection, or a failed attempt. All its forwards are gone.
    ///
    /// Returns how long to wait before the next attempt.
    pub(crate) fn disconnected(&mut self) -> Duration {
        self.malformed_reported = false;
        for entry in self.entries.values_mut() {
            entry.state = State::Unconfirmed;
        }
        let delay = FIRST_RETRY.saturating_mul(2_u32.saturating_pow(self.retries));
        self.retries = self.retries.saturating_add(1);
        delay.min(LAST_RETRY)
    }

    /// Every port that has a local address, also while disconnected.
    pub(crate) fn assigned(&self) -> Vec<Assigned> {
        self.entries
            .iter()
            .filter_map(|(server, entry)| {
                Some(Assigned {
                    forward: entry.forward(*server)?,
                    program: entry.program.clone(),
                })
            })
            .collect()
    }

    /// Takes the reports made since the last call.
    pub(crate) fn take_reports(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.reports)
    }

    fn opened(&mut self, port: OpenPort, tunnel: &mut impl Tunnel) {
        let OpenPort {
            port: server,
            address,
            program,
        } = port;
        let previous = self.entries.remove(&server);
        let current = previous.as_ref().and_then(|entry| entry.forward(server));
        let is_live = previous.is_some_and(|entry| entry.state != State::Unconfirmed);

        let local = match current {
            Some(forward) if is_live && forward.address == address => Some(forward.local),
            Some(forward) => {
                if is_live {
                    tunnel.close(forward);
                }
                self.assign(server, address, Some(forward.local), tunnel)
            }
            None => self.assign(server, address, None, tunnel),
        };
        self.entries.insert(
            server,
            Entry {
                address,
                program,
                local,
                state: State::Open,
            },
        );
    }

    /// Opens a forward on the first local port that works, and returns that port.
    fn assign(
        &mut self,
        server: ServerPort,
        address: Loopback,
        previous: Option<LocalPort>,
        tunnel: &mut impl Tunnel,
    ) -> Option<LocalPort> {
        let fixed = self.rules.fixed(server);
        let candidates = match fixed {
            Some(local) => vec![local],
            None => previous
                .into_iter()
                .chain(self.alternatives(server))
                .collect(),
        };
        for local in candidates {
            let forward = Forward {
                local,
                address,
                server,
            };
            match tunnel.open(forward) {
                Ok(()) => {
                    let expected =
                        fixed.is_some() || previous == Some(local) || local.get() == server.get();
                    if !expected {
                        self.reports.push(Report::Moved { server, local });
                    }
                    return Some(local);
                }
                Err(OpenError::Busy) => {}
                Err(OpenError::Failed(reason)) => {
                    self.reports.push(Report::ForwardFailed { server, reason });
                    return None;
                }
            }
        }
        self.reports.push(match fixed {
            Some(local) => Report::FixedPortBusy { server, local },
            None => Report::NoFreePort { server },
        });
        None
    }

    /// The local ports to try for a server port, without those that autoport uses itself.
    fn alternatives(&self, server: ServerPort) -> Vec<LocalPort> {
        ALTERNATIVES
            .into_iter()
            .filter_map(|offset| LocalPort::new(server.get().checked_add(offset)?))
            .filter(|local| {
                let used = self
                    .entries
                    .values()
                    .any(|entry| entry.local == Some(*local));
                !used && !self.rules.is_reserved(*local)
            })
            .collect()
    }
}

impl Entry {
    fn forward(&self, server: ServerPort) -> Option<Forward> {
        Some(Forward {
            local: self.local?,
            address: self.address,
            server,
        })
    }
}
