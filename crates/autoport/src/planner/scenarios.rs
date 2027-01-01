//! Runs the shared scenario files against the planner.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::{Duration, Instant},
};

use autoport_proto::{AgentStream, StreamError};
use serde::Deserialize;

use super::{Forward, OpenError, Planner, Tunnel};
use crate::config::{Config, RawConfig};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    #[serde(rename = "description")]
    _description: String,
    settings: Settings,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    ports: PortRange,
    skip: Vec<u16>,
    map: BTreeMap<String, u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortRange {
    first: u16,
    last: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    at_ms: u64,
    #[serde(rename = "do")]
    action: Action,
    ports: BTreeMap<String, ExpectedPort>,
    reports: Vec<Report>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Lines { lines: Vec<String> },
    Disconnect,
    Occupy { local: Vec<u16> },
    Release { local: Vec<u16> },
    Wait,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(Debug, PartialEq, Eq)]
struct ExpectedPort {
    local: u16,
    address: String,
    program: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[derive(Debug, PartialEq, Eq)]
enum Report {
    Moved { server: u16, local: u16 },
    NoFreePort { server: u16 },
    FixedPortBusy { server: u16, local: u16 },
    Malformed,
    Reconnect { after_ms: u64 },
    Stop { reason: StopReason },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Debug, PartialEq, Eq)]
enum StopReason {
    ClientTooOld,
    AgentTooOld,
    NotAnAgent,
}

/// A tunnel on which other programs can take local ports.
#[derive(Default)]
struct FakeTunnel {
    busy: BTreeSet<u16>,
    open: BTreeMap<u16, Forward>,
}

impl Tunnel for FakeTunnel {
    fn open(&mut self, forward: Forward) -> Result<(), OpenError> {
        let local = forward.local.get();
        if self.busy.contains(&local) {
            return Err(OpenError::Busy);
        }
        let replaced = self.open.insert(local, forward);
        assert_eq!(replaced, None, "local port {local} was opened twice");
        Ok(())
    }

    fn close(&mut self, forward: Forward) {
        let closed = self.open.remove(&forward.local.get());
        assert_eq!(closed, Some(forward), "closed a forward that is not open");
    }
}

struct Runner {
    planner: Planner,
    tunnel: FakeTunnel,
    connected: bool,
    stopped: bool,
    reports: Vec<Report>,
}

impl Runner {
    fn new(settings: Settings) -> Self {
        let raw = RawConfig {
            host: Some("server".to_owned()),
            ports: format!("{}-{}", settings.ports.first, settings.ports.last),
            skip: settings.skip,
            map: settings.map,
            agent: RawConfig::default().agent,
        };
        let config: Config = raw.try_into().unwrap();
        Self {
            planner: Planner::new(config.rules),
            tunnel: FakeTunnel::default(),
            connected: false,
            stopped: false,
            reports: Vec::new(),
        }
    }

    fn run(&mut self, action: Action, now: Instant) {
        // Timers run at their own time, not at the time of the step.
        while let Some(due) = self.planner.next_tick().filter(|due| *due <= now) {
            self.planner.tick(due, &mut self.tunnel);
        }
        match action {
            Action::Lines { lines } => self.receive(&lines, now),
            Action::Disconnect => {
                self.connected = false;
                self.tunnel.open.clear();
                let after_ms = self.planner.disconnected().as_millis();
                self.reports.push(Report::Reconnect {
                    after_ms: after_ms.try_into().unwrap(),
                });
            }
            Action::Occupy { local } => self.tunnel.busy.extend(local),
            Action::Release { local } => self.tunnel.busy.retain(|port| !local.contains(port)),
            Action::Wait => {}
        }
    }

    fn receive(&mut self, lines: &[String], now: Instant) {
        assert!(!self.stopped);
        let mut text = lines.join("\n") + "\n";
        if self.connected {
            text.insert_str(0, "autoport 1\n");
        } else {
            self.connected = true;
        }
        let mut stream = match AgentStream::open(text.as_bytes()) {
            Ok(stream) => stream.unwrap(),
            Err(error) => {
                self.stopped = true;
                let reason = match error {
                    StreamError::ClientTooOld(_) => StopReason::ClientTooOld,
                    StreamError::AgentTooOld(_) => StopReason::AgentTooOld,
                    StreamError::NotAnAgent { .. } => StopReason::NotAnAgent,
                    StreamError::Read(error) => panic!("{error}"),
                };
                self.reports.push(Report::Stop { reason });
                return;
            }
        };
        while let Some(event) = stream.next_event().unwrap() {
            self.planner.handle(event, now, &mut self.tunnel);
        }
    }

    fn take_reports(&mut self) -> Vec<Report> {
        let reports = self.planner.take_reports().into_iter().map(Report::from);
        reports.chain(std::mem::take(&mut self.reports)).collect()
    }

    fn ports(&self) -> BTreeMap<String, ExpectedPort> {
        let assigned = self.planner.assigned();
        for port in &assigned {
            let open = self.tunnel.open.get(&port.forward.local.get());
            assert!(
                !self.connected || open.is_none_or(|open| *open == port.forward),
                "{port:?} is not what is really forwarded"
            );
        }
        assert!(
            assigned.len() >= self.tunnel.open.len(),
            "a forward is open but not shown"
        );
        assigned
            .into_iter()
            .map(|port| {
                let expected = ExpectedPort {
                    local: port.forward.local.get(),
                    address: port.forward.address.to_string(),
                    program: port.program.map(|program| program.to_string()),
                };
                (port.forward.server.to_string(), expected)
            })
            .collect()
    }
}

impl From<super::Report> for Report {
    fn from(report: super::Report) -> Self {
        use super::Report as R;
        match report {
            R::Moved { server, local } => Self::Moved {
                server: server.get(),
                local: local.get(),
            },
            R::NoFreePort { server } => Self::NoFreePort {
                server: server.get(),
            },
            R::FixedPortBusy { server, local } => Self::FixedPortBusy {
                server: server.get(),
                local: local.get(),
            },
            R::Malformed(_) => Self::Malformed,
            R::ForwardFailed { reason, .. } => unreachable!("{reason}"),
        }
    }
}

#[test]
fn all_scenarios_pass() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios");
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    assert_ne!(files, Vec::<std::path::PathBuf>::new());

    let start = Instant::now();
    for path in files {
        let name = path.file_stem().unwrap().to_string_lossy();
        // The output of a failed test shows which scenario was running.
        println!("{name}");
        let scenario: Scenario = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let mut runner = Runner::new(scenario.settings);
        let mut previous = 0;
        for step in scenario.steps {
            assert!(step.at_ms >= previous, "steps are not in order of time");
            previous = step.at_ms;
            runner.run(step.action, start + Duration::from_millis(step.at_ms));
            let place = format!("{name} at {} ms", step.at_ms);
            assert_eq!(runner.ports(), step.ports, "{place}");
            assert_eq!(runner.take_reports(), step.reports, "{place}");
        }
    }
}
