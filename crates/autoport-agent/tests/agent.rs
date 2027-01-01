//! Runs the real agent and opens real ports.
#![expect(clippy::unwrap_used, reason = "helper functions of a test")]

use std::{
    collections::BTreeSet,
    io::{BufReader, Write},
    net::TcpListener,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};

use autoport_proto::{AgentStream, Event, Loopback};

const PATIENCE: Duration = Duration::from_secs(5);

struct Agent {
    process: Child,
    events: Receiver<Event>,
}

impl Agent {
    fn start() -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_autoport-agent"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let (sender, events) = channel();
        thread::spawn(move || {
            let mut stream = AgentStream::open(output).unwrap().unwrap();
            while let Some(event) = stream.next_event().unwrap() {
                if sender.send(event).is_err() {
                    return;
                }
            }
        });
        Self { process, events }
    }

    fn input(&mut self) -> &mut ChildStdin {
        self.process.stdin.as_mut().unwrap()
    }

    /// Waits for an event that matches, skipping ports opened by other tests.
    fn wait_for<T>(&self, matches: impl Fn(Event) -> Option<T>) -> T {
        loop {
            if let Some(found) = matches(self.events.recv_timeout(PATIENCE).unwrap()) {
                return found;
            }
        }
    }

    fn wait_for_open(&self, port: u16) -> (Loopback, String) {
        self.wait_for(|event| match event {
            Event::Opened(open) if open.port.get() == port => {
                Some((open.address, open.program.unwrap().to_string()))
            }
            _ => None,
        })
    }

    fn wait_for_ready(&self) {
        self.wait_for(|event| (event == Event::Ready).then_some(()));
    }

    fn exits(mut self) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status.success();
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.process.kill().unwrap();
        false
    }
}

fn bind(address: &str) -> (TcpListener, u16) {
    let listener = TcpListener::bind((address, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[test]
fn reports_ports_on_every_kind_of_address() {
    let mut agent = Agent::start();
    agent.wait_for_ready();
    for (address, expected) in [
        ("127.0.0.1", Loopback::V4),
        ("0.0.0.0", Loopback::V4),
        ("::1", Loopback::V6),
        ("::", Loopback::V6),
    ] {
        let (listener, port) = bind(address);
        let (found, program) = agent.wait_for_open(port);
        assert_eq!(found, expected, "{address}");
        assert!(program.starts_with("agent-"), "{program}");

        drop(listener);
        agent.wait_for(|event| {
            matches!(event, Event::Closed(closed) if closed.get() == port).then_some(())
        });
    }
    agent.input().flush().unwrap();
}

#[test]
fn reports_many_ports_in_the_first_list() {
    let (_listeners, mut expected): (Vec<_>, BTreeSet<_>) =
        (0..500).map(|_| bind("127.0.0.1")).unzip();
    let agent = Agent::start();
    while !expected.is_empty() {
        match agent.events.recv_timeout(PATIENCE).unwrap() {
            Event::Opened(open) => expected.remove(&open.port.get()),
            Event::Ready => break,
            _ => continue,
        };
    }
    assert_eq!(expected, BTreeSet::new());
}

#[test]
fn ignores_input_and_exits_when_it_closes() {
    let mut agent = Agent::start();
    agent.wait_for_ready();
    agent.input().write_all(b"hello\n").unwrap();

    let (_listener, port) = bind("127.0.0.1");
    agent.wait_for_open(port);

    drop(agent.process.stdin.take());
    assert!(agent.exits());
}

#[test]
fn exits_when_nobody_reads_its_output() {
    let mut process = Command::new(env!("CARGO_BIN_EXE_autoport-agent"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(process.stdout.take());
    let (_, events) = channel();
    assert!(Agent { process, events }.exits());
}
