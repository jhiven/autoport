//! Keeps a connection to the server and applies what the planner decides.

use std::{
    fs::{File, TryLockError},
    io::{self, IsTerminal},
    path::PathBuf,
    sync::mpsc::RecvTimeoutError,
    thread,
    time::{Duration, Instant},
};

use thiserror::Error;

use crate::{
    config::Config,
    describe, notify,
    paths::Paths,
    planner::{Planner, Report},
    ssh::{self, Message, OwnerError},
    status::{self, Connection, Status},
};

/// How long a background connection may take until the agent answers. In the foreground the owner
/// may still be typing a passphrase.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// `autoport list` holds the lock for an instant to see if a client runs. That must not look like
/// another client.
const LOCK_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Foreground,
    Background,
}

#[derive(Debug, Error)]
pub(crate) enum ClientError {
    #[error("autoport is already running. See its ports with: autoport list")]
    AlreadyRunning,
    #[error("could not use {path}")]
    Runtime {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not start ssh. Is OpenSSH installed?")]
    StartSsh(#[source] io::Error),
    #[error(transparent)]
    Ssh(#[from] OwnerError),
}

/// Runs until there is a problem that only the owner can solve.
pub(crate) fn run(config: &Config, paths: &Paths, mode: Mode) -> Result<(), ClientError> {
    // Unlocked by the system when this process ends, however it ends.
    let _lock = lock(paths)?;
    status::clear(paths);
    ssh::close_leftover(&paths.control_socket());

    let mut client = Client {
        config,
        paths,
        mode,
        planner: Planner::new(config.rules.clone()),
        shown: None,
    };
    loop {
        let reason = client.connect_once()?;
        let delay = client.planner.disconnected();
        eprintln!("{reason}. Trying again in {} s", delay.as_secs());
        client.show(Connection::Lost(reason));
        thread::sleep(delay);
    }
}

fn lock(paths: &Paths) -> Result<File, ClientError> {
    let path = paths.lock_file();
    let file = paths
        .create_runtime()
        .and_then(|()| File::create(&path))
        .map_err(|source| ClientError::Runtime {
            path: path.clone(),
            source,
        })?;
    let give_up_at = Instant::now() + LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < give_up_at => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => return Err(ClientError::AlreadyRunning),
            Err(TryLockError::Error(source)) => return Err(ClientError::Runtime { path, source }),
        }
    }
}

struct Client<'a> {
    config: &'a Config,
    paths: &'a Paths,
    mode: Mode,
    planner: Planner,
    /// The last status that was written.
    shown: Option<Status>,
}

impl Client<'_> {
    /// Connects and forwards ports until the connection ends. Returns why it ended.
    fn connect_once(&mut self) -> Result<String, ClientError> {
        if self.shown.is_none() {
            eprintln!("Connecting to {}", self.config.host.as_str());
            self.show(Connection::Connecting);
        }
        let interactive = self.mode == Mode::Foreground;
        let mut ssh = ssh::Connection::start(
            &self.config.host,
            &self.config.agent,
            &self.paths.control_socket(),
            interactive,
        )
        .map_err(ClientError::StartSsh)?;

        let answer_by = (!interactive).then(|| Instant::now() + ANSWER_TIMEOUT);
        let mut connected = false;
        loop {
            let wake_at = if connected {
                self.planner.next_tick()
            } else {
                answer_by
            };
            match ssh.receive(wake_at) {
                Ok(Message::Connected) => {
                    connected = true;
                    eprintln!("Connected");
                }
                Ok(Message::Event(event)) => {
                    self.planner
                        .handle(event, Instant::now(), &mut ssh.tunnel());
                }
                Ok(Message::Rejected(error)) => return Err(OwnerError::from(error).into()),
                Err(RecvTimeoutError::Timeout) if connected => {}
                Err(RecvTimeoutError::Timeout) => return Ok("The server did not answer".into()),
                Err(RecvTimeoutError::Disconnected) => return Ok(ssh.finish()?),
            }
            self.planner.tick(Instant::now(), &mut ssh.tunnel());
            self.report();
            if connected {
                self.show(Connection::Connected);
            }
        }
    }

    fn report(&mut self) {
        for report in self.planner.take_reports() {
            let text = explain(&report);
            eprintln!("{text}");
            if self.mode == Mode::Background && !matches!(report, Report::Malformed(_)) {
                notify::send(&text);
            }
        }
    }

    /// Logs new and removed ports, and updates the status file if anything changed.
    fn show(&mut self, connection: Connection) {
        let ports: Vec<_> = self.planner.assigned().iter().map(Into::into).collect();
        let status = Status { connection, ports };
        if self.shown.as_ref() == Some(&status) {
            return;
        }
        let before = self.shown.as_ref().map_or(&[][..], |shown| &shown.ports);
        for port in before.iter().filter(|port| !status.ports.contains(port)) {
            eprintln!("- {port}");
        }
        for port in status.ports.iter().filter(|port| !before.contains(port)) {
            if io::stderr().is_terminal() {
                eprintln!("+ {port:#}");
            } else {
                eprintln!("+ {port}");
            }
        }
        if let Err(error) = status::write(self.paths, &status) {
            eprintln!("Could not update the port list: {}", describe(&error));
        }
        self.shown = Some(status);
    }
}

fn explain(report: &Report) -> String {
    match report {
        Report::Moved { server, local } => format!(
            "Port {server} is in use on this computer. Open http://localhost:{local} instead"
        ),
        Report::NoFreePort { server } => format!(
            "Port {server} is not forwarded: it is in use on this computer, and so are its \
             alternatives. Free one and restart the server program"
        ),
        Report::FixedPortBusy { server, local } => format!(
            "Port {server} is not forwarded: its chosen local port {local} is in use on this \
             computer. Free it and restart the server program"
        ),
        Report::ForwardFailed { server, reason } => {
            format!("Port {server} is not forwarded: {reason}")
        }
        Report::Malformed(error) => format!("Ignored an invalid message from the agent: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_look_at_the_lock_is_not_another_client() {
        let folder = tempfile::TempDir::new().unwrap();
        let paths = Paths::in_folder(folder.path());
        paths.create_runtime().unwrap();
        let reader = File::create(paths.lock_file()).unwrap();
        reader.lock_shared().unwrap();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            drop(reader);
        });

        let _client = lock(&paths).unwrap();
        assert!(matches!(lock(&paths), Err(ClientError::AlreadyRunning)));
    }
}
