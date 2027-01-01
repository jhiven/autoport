//! Runs the real client and the real agent, connected by a temporary OpenSSH server.
//!
//! Client and server share one computer here. So the server's own program already uses the local
//! port with the same number, and a forward normally moves by 10000.
#![expect(clippy::unwrap_used, reason = "helper functions of a test")]

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU16, Ordering},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(15);
const NEEDS_OWNER: i32 = 78;

/// A folder with an SSH server, its keys, and the settings of one client.
struct World {
    folder: TempDir,
    sshd: Option<Child>,
    ssh_port: u16,
}

impl World {
    fn new(settings: &str) -> Self {
        let agent = Path::new(env!("CARGO_BIN_EXE_autoport")).with_file_name("autoport-agent");
        assert!(agent.exists(), "run the tests with: cargo test --workspace");
        Self::with_server_script(settings, &format!("exec '{}'", agent.display()))
    }

    /// The server runs this shell script, whatever the client asks for.
    fn with_server_script(settings: &str, script: &str) -> Self {
        let folder = TempDir::new().unwrap();
        let mut world = Self {
            folder,
            sshd: None,
            ssh_port: free_port(),
        };
        let path = |name: &str| world.path(name).display().to_string();
        let port = world.ssh_port;

        for name in ["host_key", "user_key"] {
            create_key(&world.path(name));
        }
        fs::copy(world.path("user_key.pub"), world.path("authorized_keys")).unwrap();
        world.write("script", script);
        world.write(
            "sshd_config",
            &format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\n\
                 PidFile none\nStrictModes no\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nForceCommand sh {}\n",
                path("host_key"),
                path("authorized_keys"),
                path("script"),
            ),
        );
        world.write(
            "ssh_config",
            &format!(
                "Host box\nHostName 127.0.0.1\nPort {port}\nIdentityFile {}\nIdentitiesOnly yes\n\
                 IdentityAgent none\nUserKnownHostsFile {}\nGlobalKnownHostsFile none\n\
                 LocalForward 1 127.0.0.1:1\nRemoteCommand false\n",
                path("user_key"),
                path("known_hosts"),
            ),
        );
        world.trust_host_key();

        // ssh has no variable for its settings file, so a wrapper comes first in PATH.
        fs::create_dir(world.path("bin")).unwrap();
        let ssh_config = path("ssh_config");
        world.write(
            "bin/ssh",
            &format!("#!/bin/sh\nexec /usr/bin/ssh -F '{ssh_config}' \"$@\"\n"),
        );
        let executable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(world.path("bin/ssh"), executable).unwrap();

        fs::create_dir_all(world.path("config/autoport")).unwrap();
        world.write(
            "config/autoport/config.toml",
            &format!("host = 'box'\n{settings}"),
        );
        world.start_sshd();
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    fn trust_host_key(&self) {
        let key = fs::read_to_string(self.path("host_key.pub")).unwrap();
        self.write(
            "known_hosts",
            &format!("[127.0.0.1]:{} {key}", self.ssh_port),
        );
    }

    fn start_sshd(&mut self) {
        let sshd = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(self.path("sshd_config"))
            .stdin(Stdio::null())
            .stderr(fs::File::create(self.path("sshd.log")).unwrap())
            .spawn()
            .unwrap();
        self.sshd = Some(sshd);
        let port = self.ssh_port;
        wait_until("sshd answers", || {
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_autoport"));
        command
            .args(arguments)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.folder.path())
            .env("XDG_RUNTIME_DIR", self.folder.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .stdin(Stdio::null());
        command
    }

    fn start_client(&self) -> Client {
        let log = fs::File::create(self.path("client.log")).unwrap();
        let process = self
            .command(&["run", "--background"])
            .stderr(log)
            .spawn()
            .unwrap();
        Client(process)
    }

    /// Starts a client and waits until its own log says that it is connected. At the very start,
    /// the list may still come from an earlier client.
    fn restart_client(&self) -> Client {
        let client = self.start_client();
        wait_until("the new client connects", || {
            let log = fs::read_to_string(self.path("client.log")).unwrap();
            log.contains("Connected")
        });
        client
    }

    /// Runs a client that is expected to stop by itself.
    fn run_client(&self) -> Output {
        let client = self.start_client();
        let status = client.wait();
        Output {
            status,
            stdout: Vec::new(),
            stderr: fs::read(self.path("client.log")).unwrap(),
        }
    }

    fn list(&self) -> String {
        let output = self.command(&["list"]).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    fn wait_for_list(&self, text: &str) {
        wait_until(&format!("the list contains {text:?}"), || {
            self.list().contains(text)
        });
    }

    /// The `ssh` and agent processes that belong to this world.
    fn processes(&self, pattern: &str) -> Vec<String> {
        let pattern = format!("{pattern}.*{}", self.folder.path().display());
        let output = Command::new("pgrep").args(["-f", &pattern]).output();
        let pids = String::from_utf8(output.unwrap().stdout).unwrap();
        pids.lines().map(ToOwned::to_owned).collect()
    }

    /// Agents are found through their parent, because their command line is always the same.
    fn agents(&self) -> Vec<String> {
        let mut parents = vec![self.sshd.as_ref().unwrap().id().to_string()];
        let mut agents = Vec::new();
        while let Some(parent) = parents.pop() {
            let output = Command::new("pgrep").args(["-l", "-P", &parent]).output();
            for line in String::from_utf8(output.unwrap().stdout).unwrap().lines() {
                let (pid, name) = line.split_once(' ').unwrap();
                if name.starts_with("autoport-agent") {
                    agents.push(pid.to_owned());
                }
                parents.push(pid.to_owned());
            }
        }
        agents
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if thread::panicking() {
            for log in ["client.log", "sshd.log"] {
                let text = fs::read_to_string(self.path(log)).unwrap_or_default();
                eprintln!("--- {log}\n{text}");
            }
        }
        if let Some(mut sshd) = self.sshd.take() {
            let _ = sshd.kill();
            let _ = sshd.wait();
        }
    }
}

struct Client(Child);

impl Client {
    fn wait(mut self) -> std::process::ExitStatus {
        let mut status = None;
        wait_until("the client stops", || {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }

    /// Ends the client as a crash would.
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn create_key(path: &Path) {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

fn kill(pids: &[String]) {
    assert_ne!(pids, [] as [String; 0]);
    let status = Command::new("kill").arg("-KILL").args(pids).status();
    assert!(status.unwrap().success());
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// A port whose alternatives are free as well. Each call returns another one.
///
/// All of them stay below 32768. Linux uses the ports above for outgoing connections, which could
/// take one in the middle of a test.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let spread = u16::try_from(std::process::id() % 1000).unwrap();
    loop {
        let port = 1_100 + spread + NEXT.fetch_add(1, Ordering::Relaxed);
        let is_free = [0, 10_000, 20_000, 30_000].iter().all(|offset| {
            TcpListener::bind(("127.0.0.1", port + offset)).is_ok()
                && TcpListener::bind(("::1", port + offset)).is_ok()
        });
        if is_free {
            return port;
        }
    }
}

/// A server program that answers every connection with its name.
fn serve(address: &str, port: u16, name: &'static str) -> Server {
    let listener = TcpListener::bind((address, port)).unwrap();
    let handle = listener.try_clone().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            if stream.write_all(name.as_bytes()).is_err() {
                return;
            }
        }
    });
    Server(handle)
}

struct Server(TcpListener);

impl Drop for Server {
    fn drop(&mut self) {
        // The accepting thread holds a second handle to the socket. This ends it as well.
        self.0.set_nonblocking(true).unwrap();
        let _ = TcpStream::connect(self.0.local_addr().unwrap());
    }
}

fn ask(address: &str, port: u16) -> Option<String> {
    let mut stream = TcpStream::connect((address, port)).ok()?;
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer)
}

fn assert_forwarded(port: u16, name: &str) {
    for address in ["127.0.0.1", "::1"] {
        assert_eq!(ask(address, port).as_deref(), Some(name), "{address}");
    }
}

fn only(port: u16) -> String {
    format!("ports = '{port}-{port}'")
}

#[test]
fn forwards_a_port_and_removes_it_when_it_closes() {
    let port = free_port();
    let world = World::new(&only(port));
    let _client = world.start_client();
    world.wait_for_list("Connected.");
    assert!(world.list().contains("No ports are open"));

    let started = Instant::now();
    let server = serve("127.0.0.1", port, "web");
    wait_until("the port is forwarded", || {
        ask("127.0.0.1", port + 10_000).is_some()
    });
    println!("usable after {:?}", started.elapsed());
    assert_forwarded(port + 10_000, "web");
    world.wait_for_list(&format!("http://localhost:{}", port + 10_000));

    drop(server);
    world.wait_for_list("No ports are open");
    for address in ["127.0.0.1", "::1"] {
        assert!(TcpListener::bind((address, port + 10_000)).is_ok());
    }
}

#[test]
fn reaches_a_server_that_only_listens_on_ipv6() {
    let (port, local) = (free_port(), free_port());
    let world = World::new(&format!("{}\nmap = {{ {port} = {local} }}", only(port)));
    let _server = serve("::1", port, "six");
    let _client = world.start_client();
    world.wait_for_list(&format!("http://localhost:{local}"));
    assert_forwarded(local, "six");
}

#[test]
fn moves_on_if_either_local_address_is_busy() {
    for busy in ["127.0.0.1", "::1"] {
        let port = free_port();
        let world = World::new(&only(port));
        let _other = serve(busy, port + 10_000, "other");
        let _server = serve("127.0.0.1", port, "web");
        let _client = world.start_client();
        world.wait_for_list(&format!("http://localhost:{}", port + 20_000));
        assert_forwarded(port + 20_000, "web");
        assert_eq!(ask(busy, port + 10_000).as_deref(), Some("other"));
    }
}

#[test]
fn reconnects_after_ssh_or_the_agent_is_killed() {
    let port = free_port();
    let world = World::new(&only(port));
    let _server = serve("127.0.0.1", port, "web");
    let _client = world.start_client();
    let address = format!("http://localhost:{}", port + 10_000);
    world.wait_for_list(&address);

    let old_agents = world.agents();
    kill(&world.processes("ssh -F"));
    wait_until("a new agent runs", || {
        let agents = world.agents();
        !agents.is_empty() && agents != old_agents
    });
    wait_until("the port works again", || {
        ask("127.0.0.1", port + 10_000).is_some()
    });

    let old_agents = world.agents();
    kill(&old_agents);
    wait_until("another new agent runs", || {
        let agents = world.agents();
        !agents.is_empty() && agents != old_agents
    });
    wait_until("the port works again", || {
        ask("127.0.0.1", port + 10_000).is_some()
    });
    world.wait_for_list("Connected.");
    world.wait_for_list(&address);
}

#[test]
fn notices_an_ended_agent_while_a_browser_is_connected() {
    let port = free_port();
    let world = World::new(&only(port));
    // Never answers, so that connections stay open.
    let _server = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let _client = world.start_client();
    world.wait_for_list(&format!("http://localhost:{}", port + 10_000));
    let _browser = TcpStream::connect(("127.0.0.1", port + 10_000)).unwrap();

    let old_agents = world.agents();
    kill(&old_agents);
    wait_until("a new agent runs", || {
        let agents = world.agents();
        !agents.is_empty() && agents != old_agents
    });
}

#[test]
fn a_crash_leaves_nothing_behind() {
    let port = free_port();
    let world = World::new(&only(port));
    let _server = serve("127.0.0.1", port, "web");
    let mut client = world.start_client();
    let address = format!("http://localhost:{}", port + 10_000);
    world.wait_for_list(&address);

    client.kill();
    assert!(world.list().contains("not running"));
    wait_until("ssh and the agent end", || {
        world.processes("ssh -F").is_empty() && world.agents().is_empty()
    });

    let _client = world.restart_client();
    world.wait_for_list(&address);
    assert_forwarded(port + 10_000, "web");
}

#[test]
fn a_crash_with_an_open_browser_connection_is_cleaned_up_at_the_next_start() {
    let port = free_port();
    let world = World::new(&only(port));
    let _server = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut client = world.start_client();
    let address = format!("http://localhost:{}", port + 10_000);
    world.wait_for_list(&address);
    let _browser = TcpStream::connect(("127.0.0.1", port + 10_000)).unwrap();
    client.kill();

    // The same address is only free if the old ssh is gone.
    let _client = world.restart_client();
    world.wait_for_list(&address);
}

#[test]
fn only_one_copy_runs() {
    // With the default range, this client would also forward the ports of the other tests.
    let world = World::new(&only(free_port()));
    let _client = world.start_client();
    world.wait_for_list("Connected.");
    let second = world.command(&["run"]).output().unwrap();
    assert_eq!(second.status.code(), Some(NEEDS_OWNER));
    let message = String::from_utf8(second.stderr).unwrap();
    assert!(message.contains("already running"), "{message}");
}

fn assert_stops(world: &World, expected: &str) {
    let output = world.run_client();
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains(expected), "{message}");
    assert_eq!(output.status.code(), Some(NEEDS_OWNER), "{message}");
}

#[test]
fn stops_if_the_agent_is_missing() {
    let world = World::with_server_script("", "/nonexistent/autoport-agent");
    assert_stops(
        &world,
        "the agent could not be started on the server as .local/bin/autoport-agent",
    );
}

#[test]
fn stops_if_the_login_is_refused() {
    let world = World::new("");
    world.write("authorized_keys", "");
    assert_stops(&world, "the server refused the login");
}

#[test]
fn stops_if_the_host_key_changed_or_is_unknown() {
    let world = World::new("");
    create_key(&world.path("other"));
    fs::rename(world.path("other.pub"), world.path("host_key.pub")).unwrap();
    world.trust_host_key();
    assert_stops(&world, "THE IDENTITY OF THE SERVER");

    world.write("known_hosts", "");
    assert_stops(&world, "THE IDENTITY OF THE SERVER");
}

#[test]
fn stops_if_the_server_prints_something_else() {
    let world = World::with_server_script("", "echo Welcome");
    assert_stops(&world, "\"Welcome\"");
}

#[test]
fn stops_if_the_agent_has_another_version() {
    let world = World::with_server_script("", "echo autoport 999");
    assert_stops(&world, "Update the client");
}

#[test]
fn survives_hostile_agent_output() {
    let port = free_port();
    let script = format!(
        "echo autoport 1\necho 'open 99999 v4 node'\nprintf 'open {port} v4 \\033[2J\\n'\n\
         head -c 3000000 /dev/zero\necho\necho 'open {port} v4 $(reboot)'\n\
         echo 'open {port} v4 node'\necho ready\nexec cat\n"
    );
    let world = World::with_server_script(&only(port), &script);
    let _client = world.start_client();
    world.wait_for_list(&format!("http://localhost:{port}"));
    let log = fs::read_to_string(world.path("client.log")).unwrap();
    assert_eq!(
        log.matches("Ignored an invalid message").count(),
        1,
        "{log}"
    );
    assert!(!log.contains(|c: char| c.is_control() && c != '\n'));
}

#[test]
fn a_wrong_setting_is_explained() {
    let world = World::new("ports = 'many'");
    assert_stops(&world, "\"many\" is not a range");
}

#[test]
fn list_says_if_nothing_runs() {
    let world = World::new("");
    let output = world.command(&["list"]).output().unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("not running"), "{text}");
}

#[test]
fn installs_and_uninstalls_the_service() {
    let world = World::new("");
    // Only records what it was asked to do.
    let calls = world.path("calls");
    world.write(
        "bin/systemctl",
        &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", calls.display()),
    );
    let executable = fs::Permissions::from_mode(0o755);
    fs::set_permissions(world.path("bin/systemctl"), executable).unwrap();
    let unit = world.path("config/systemd/user/autoport.service");
    let program = world.path(".local/bin/autoport");

    // The second time updates the first.
    for _ in 0..2 {
        assert!(world.command(&["install"]).status().unwrap().success());
        assert!(unit.exists());
        let version = Command::new(&program).arg("--version").status();
        assert!(version.unwrap().success());
    }
    let asked = fs::read_to_string(&calls).unwrap();
    assert!(asked.ends_with("--user enable autoport.service\n--user restart autoport.service\n"));

    assert!(world.command(&["uninstall"]).status().unwrap().success());
    assert!(!unit.exists() && !program.exists());
    assert!(world.path("config/autoport/config.toml").exists());
    let asked = fs::read_to_string(&calls).unwrap();
    assert!(asked.contains("--user disable --now autoport.service\n"));
    assert!(world.command(&["uninstall"]).status().unwrap().success());
}

#[test]
fn says_how_to_set_the_server() {
    let world = World::new("");
    fs::remove_file(world.path("config/autoport/config.toml")).unwrap();
    assert_stops(&world, "host = \"my-server\"");
}

#[test]
fn starts_the_agent_from_the_path_in_the_settings() {
    // Sends back the command that the client asked for.
    let script = "echo \"$SSH_ORIGINAL_COMMAND\"";
    let world = World::with_server_script("agent = '/opt/tools/agent'", script);
    assert_stops(&world, "the server sent \"/opt/tools/agent\"");
}

#[test]
fn watch_opens_a_port_in_the_browser() {
    let port = free_port();
    let world = World::new(&only(port));
    let _server = serve("127.0.0.1", port, "web");
    let _client = world.start_client();
    let address = format!("http://localhost:{}", port + 10_000);
    world.wait_for_list(&address);

    // Only records what it was asked to open.
    let opened = world.path("opened");
    world.write(
        "bin/xdg-open",
        &format!("#!/bin/sh\necho \"$1\" > '{}'\n", opened.display()),
    );
    let executable = fs::Permissions::from_mode(0o755);
    fs::set_permissions(world.path("bin/xdg-open"), executable).unwrap();

    // `script` provides the terminal.
    let command = format!(
        "stty cols 90 rows 20; '{}' watch",
        env!("CARGO_BIN_EXE_autoport")
    );
    let environment = world.command(&[]);
    let variables = environment
        .get_envs()
        .filter_map(|(name, value)| Some((name, value?)));
    let mut terminal = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .envs(variables)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(fs::File::create(world.path("screen")).unwrap())
        .spawn()
        .unwrap();
    wait_until("the port is on the screen", || {
        let screen = fs::read(world.path("screen")).unwrap();
        String::from_utf8_lossy(&screen).contains(&address)
    });
    let keyboard = terminal.stdin.as_mut().unwrap();
    keyboard.write_all(b"\r").unwrap();
    wait_until("the browser opens", || {
        fs::read_to_string(&opened).is_ok_and(|text| text.trim() == address)
    });
    terminal.stdin.as_mut().unwrap().write_all(b"q").unwrap();
    assert!(Client(terminal).wait().success());
}
