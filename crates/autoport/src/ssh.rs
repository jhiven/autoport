//! One OpenSSH connection that runs the agent and carries all forwards.
//!
//! The `ssh` process is a multiplexing master: further `ssh -O` commands reach it through a
//! control socket and add or remove forwards while it runs. See `ssh(1)` and `ssh_config(5)`.

use std::{
    fs, io,
    io::{BufReader, Read},
    net::{IpAddr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use autoport_proto::{AgentStream, Event, Line, LineReader, Loopback, StreamError};
use thiserror::Error;

use crate::{
    config::{AgentPath, Host, LocalPort},
    planner::{Forward, OpenError, Tunnel},
};

/// Control commands only talk to a local process.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `ssh` may take to end by itself after the agent is gone. It waits for open browser
/// connections, which would otherwise keep it alive.
const EXIT_TIMEOUT: Duration = Duration::from_secs(1);
/// How many of the last lines of `ssh` are kept to explain a failure.
const KEPT_LINES: usize = 10;

/// What a connection has to say.
#[derive(Debug)]
pub(crate) enum Message {
    /// The agent answered and its version is supported.
    Connected,
    Event(Event),
    /// The connection cannot be used.
    Rejected(StreamError),
}

/// A problem that connecting again does not solve.
#[derive(Debug, Error)]
pub(crate) enum OwnerError {
    #[error(
        "the agent could not be started on the server as {path}. Copy autoport-agent there and make \
         it executable, or set its path with \"agent\" in the settings. The server said: {message}"
    )]
    AgentMissing { path: String, message: String },
    #[error(
        "the server refused the login. Check that \"ssh\" works without a password, and that a \
         key with a passphrase is loaded in ssh-agent. ssh said: {0}"
    )]
    LoginRefused(String),
    #[error(
        "THE IDENTITY OF THE SERVER IS UNKNOWN OR HAS CHANGED, so nothing was sent to it. If you \
         did not expect this, find out why before you connect again. ssh said: {0}"
    )]
    HostKey(String),
    #[error(transparent)]
    Agent(#[from] StreamError),
}

/// A running `ssh` process. Dropping it ends the process and all its forwards.
pub(crate) struct Connection {
    process: Child,
    /// Never written to. It closes when this program ends, even after a crash, and then the agent
    /// and `ssh` end too.
    _stdin: Option<ChildStdin>,
    messages: Receiver<Message>,
    errors: Option<JoinHandle<Vec<String>>>,
    control: Control,
    agent: AgentPath,
}

impl Connection {
    /// Starts to connect. If `interactive`, `ssh` may ask questions on the terminal.
    pub(crate) fn start(
        host: &Host,
        agent: &AgentPath,
        socket: &Path,
        interactive: bool,
    ) -> io::Result<Self> {
        let control = Control {
            socket: socket.to_owned(),
        };
        control.remove_socket();

        let mut command = Command::new("ssh");
        command.args(["-M", "-T", "-a", "-x"]);
        command.arg("-S").arg(control.escaped_socket());
        for option in [
            "ControlPersist=no",
            // The owner's own settings for this host may include forwards or a command.
            "ClearAllForwardings=yes",
            "RemoteCommand=none",
            "PermitLocalCommand=no",
            "ConnectTimeout=10",
            "ServerAliveInterval=10",
            "ServerAliveCountMax=2",
            "LogLevel=ERROR",
        ] {
            command.args(["-o", option]);
        }
        command.args(if interactive {
            ["-o", "StrictHostKeyChecking=ask"].as_slice()
        } else {
            &["-o", "StrictHostKeyChecking=yes", "-o", "BatchMode=yes"]
        });
        let mut process = command
            .args(["--", host.as_str(), agent.as_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let (sender, messages) = channel();
        if let Some(stdout) = process.stdout.take() {
            thread::spawn(move || read_messages(stdout, &sender));
        }
        let errors = process
            .stderr
            .take()
            .map(|stderr| thread::spawn(move || read_errors(stderr)));
        Ok(Self {
            _stdin: process.stdin.take(),
            process,
            messages,
            errors,
            control,
            agent: agent.clone(),
        })
    }

    /// Waits for the next message, at most until `deadline`.
    ///
    /// Fails with `Disconnected` when the agent is gone. Then call [`finish`](Self::finish).
    pub(crate) fn receive(&self, deadline: Option<Instant>) -> Result<Message, RecvTimeoutError> {
        match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                self.messages.recv_timeout(left)
            }
            None => self
                .messages
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected),
        }
    }

    /// The forwards of this connection.
    pub(crate) fn tunnel(&mut self) -> impl Tunnel {
        &mut self.control
    }

    /// Ends a connection whose agent is gone, and explains why it ended.
    pub(crate) fn finish(mut self) -> Result<String, OwnerError> {
        let status = wait(&mut self.process, EXIT_TIMEOUT).ok().flatten();
        self.stop();
        let lines = self
            .errors
            .take()
            .and_then(|errors| errors.join().ok())
            .unwrap_or_default();
        explain_end(status, &lines, &self.agent)
    }

    fn stop(&mut self) {
        // Both fail only if the process has already ended.
        let _ = self.process.kill();
        let _ = self.process.wait();
        self.control.remove_socket();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ends an `ssh` process that an earlier, crashed client may have left behind.
pub(crate) fn close_leftover(socket: &Path) {
    let control = Control {
        socket: socket.to_owned(),
    };
    if socket.exists() {
        // Fails if nothing listens on the socket any more, which is fine too.
        let _ = control.run("exit", &[]);
        control.remove_socket();
    }
}

fn read_messages(stdout: ChildStdout, sender: &Sender<Message>) {
    let mut stream = match AgentStream::open(BufReader::new(stdout)) {
        Ok(Some(stream)) => stream,
        Ok(None) | Err(StreamError::Read(_)) => return,
        Err(error) => {
            // Sending only fails if the connection was dropped. The same is true below.
            let _ = sender.send(Message::Rejected(error));
            return;
        }
    };
    if sender.send(Message::Connected).is_err() {
        return;
    }
    while let Ok(Some(event)) = stream.next_event() {
        if sender.send(Message::Event(event)).is_err() {
            return;
        }
    }
}

/// Collects the last lines, without control characters, until `ssh` ends.
fn read_errors(stderr: ChildStderr) -> Vec<String> {
    let mut reader = LineReader::new(BufReader::new(stderr));
    let mut lines = Vec::new();
    while let Ok(Some(line)) = reader.next_line() {
        let Line::Complete(bytes) = line else {
            continue;
        };
        let line = printable(&bytes);
        if line.is_empty() {
            continue;
        }
        if lines.len() == KEPT_LINES {
            lines.remove(0);
        }
        lines.push(line);
    }
    lines
}

fn printable(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    text.trim().to_owned()
}

/// OpenSSH uses exit code 255 for every problem of its own, so its messages have to tell them
/// apart. An unknown message counts as a network problem and is shown.
fn explain_end(
    status: Option<ExitStatus>,
    lines: &[String],
    agent: &AgentPath,
) -> Result<String, OwnerError> {
    let last = lines.last().cloned().unwrap_or_default();
    let find = |text: &str| lines.iter().find(|line| line.contains(text)).cloned();

    match status.and_then(|status| status.code()) {
        // The shell on the server could not find or start the agent.
        Some(126 | 127) => {
            return Err(OwnerError::AgentMissing {
                path: agent.as_str().to_owned(),
                message: last,
            });
        }
        Some(255) => {
            if let Some(line) = find("IDENTIFICATION HAS CHANGED")
                .or_else(|| find("Host key verification failed"))
                .or_else(|| find("host key is known"))
            {
                return Err(OwnerError::HostKey(line));
            }
            if let Some(line) = find("Permission denied (") {
                return Err(OwnerError::LoginRefused(line));
            }
        }
        _ => {}
    }
    Ok(if last.is_empty() {
        "The connection ended".to_owned()
    } else {
        format!("The connection ended: {last}")
    })
}

/// Waits for a process, at most for `timeout`.
fn wait(process: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    const STEP: Duration = Duration::from_millis(5);
    let deadline = Instant::now() + timeout;
    loop {
        let status = process.try_wait()?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        thread::sleep(STEP);
    }
}

/// Sends commands to the running `ssh` process.
struct Control {
    socket: PathBuf,
}

impl Control {
    /// Runs `ssh -O <command>`. On failure, returns what `ssh` said.
    fn run(&self, command: &str, forwards: &[String]) -> Result<(), String> {
        let mut ssh = Command::new("ssh");
        // Without the owner's settings, which could add forwards of their own.
        ssh.args(["-F", "none", "-O", command, "-S"])
            .arg(self.escaped_socket());
        for forward in forwards {
            ssh.args(["-L", forward]);
        }
        let mut process = ssh
            // The name is required but not used, because the connection already exists.
            .arg("autoport")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;

        let status = wait(&mut process, CONTROL_TIMEOUT).map_err(|error| error.to_string())?;
        let Some(status) = status else {
            let _ = process.kill();
            let _ = process.wait();
            return Err("ssh did not respond".to_owned());
        };
        if status.success() {
            return Ok(());
        }
        let mut message = Vec::new();
        if let Some(stderr) = process.stderr.take() {
            let _ = stderr.take(1000).read_to_end(&mut message);
        }
        Err(printable(&message))
    }

    /// `ssh` replaces `%` sequences in this path.
    fn escaped_socket(&self) -> String {
        self.socket.to_string_lossy().replace('%', "%%")
    }

    fn remove_socket(&self) {
        // Usually it does not exist, because ssh removes it.
        let _ = fs::remove_file(&self.socket);
    }
}

impl Tunnel for &mut Control {
    fn open(&mut self, forward: Forward) -> Result<(), OpenError> {
        let addresses = free_addresses(forward.local)?;
        let arguments = arguments(forward, &addresses);
        let Err(message) = self.run("forward", &arguments) else {
            return Ok(());
        };
        // One of the addresses may have been opened. This fails for the other, as expected.
        let _ = self.run("cancel", &arguments);
        // Another program may have taken the port since it was checked.
        free_addresses(forward.local)?;
        Err(OpenError::Failed(message))
    }

    fn close(&mut self, forward: Forward) {
        // Cancelling an address that was never opened does no harm. ssh reports success even if
        // it fails, and a forward that stays open only points to a closed port.
        let all = [Loopback::V4, Loopback::V6].map(Loopback::ip);
        let _ = self.run("cancel", &arguments(forward, &all));
    }
}

/// One `-L` argument for each local address.
///
/// Both addresses are named explicitly. For a plain port number, ssh reports success even if only
/// one of them could be opened, and a browser may then reach another program on the other.
fn arguments(forward: Forward, addresses: &[IpAddr]) -> Vec<String> {
    let target = SocketAddr::new(forward.address.ip(), forward.server.get());
    addresses
        .iter()
        .map(|address| {
            format!(
                "{}:{target}",
                SocketAddr::new(*address, forward.local.get())
            )
        })
        .collect()
}

/// Checks that no other program uses the port on any loopback address, and returns the addresses
/// that exist on this computer.
fn free_addresses(port: LocalPort) -> Result<Vec<IpAddr>, OpenError> {
    let mut free = Vec::new();
    for address in [Loopback::V4, Loopback::V6].map(Loopback::ip) {
        match TcpListener::bind((address, port.get())) {
            Ok(_) => free.push(address),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(OpenError::Busy),
            // IPv6 is turned off on this computer.
            Err(_) if address.is_ipv6() => {}
            Err(error) => return Err(OpenError::Failed(error.to_string())),
        }
    }
    Ok(free)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use autoport_proto::ServerPort;

    use super::*;

    #[test]
    fn names_both_local_addresses() {
        let forward = Forward {
            local: LocalPort::new(18080).unwrap(),
            address: Loopback::V6,
            server: ServerPort::new(8080).unwrap(),
        };
        let all = [Loopback::V4, Loopback::V6].map(Loopback::ip);
        assert_eq!(
            arguments(forward, &all),
            ["127.0.0.1:18080:[::1]:8080", "[::1]:18080:[::1]:8080"]
        );
    }

    #[test]
    fn a_port_in_use_on_one_address_is_busy() {
        for address in ["127.0.0.1", "::1", "0.0.0.0", "::"] {
            let other = TcpListener::bind((address, 0)).unwrap();
            let port = LocalPort::new(other.local_addr().unwrap().port()).unwrap();
            assert_eq!(free_addresses(port), Err(OpenError::Busy), "{address}");
            drop(other);
            assert_eq!(free_addresses(port).unwrap().len(), 2, "{address}");
        }
    }

    #[test]
    fn tells_problems_for_the_owner_from_network_problems() {
        let agent = AgentPath::parse("agent".to_owned()).unwrap();
        let end = |code: i32, line: &str| {
            explain_end(
                Some(ExitStatus::from_raw(code << 8)),
                &[line.to_owned()],
                &agent,
            )
        };
        assert!(matches!(
            end(127, "bash: autoport-agent: not found"),
            Err(OwnerError::AgentMissing { .. })
        ));
        assert!(matches!(
            end(255, "dev@box: Permission denied (publickey)."),
            Err(OwnerError::LoginRefused(_))
        ));
        assert!(matches!(
            end(255, "Host key verification failed."),
            Err(OwnerError::HostKey(_))
        ));
        assert_eq!(
            end(255, "connect to host box port 22: No route to host").unwrap(),
            "The connection ended: connect to host box port 22: No route to host"
        );
        assert_eq!(
            explain_end(None, &[], &agent).unwrap(),
            "The connection ended"
        );
    }

    #[test]
    fn removes_control_characters() {
        assert_eq!(printable(b"\x1b[31mred\x07\r"), "[31mred");
    }
}
