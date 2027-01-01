# autoport

Start a development server on a remote machine and open it on your laptop as if it ran there:
`pnpm run dev` on the server, `http://localhost:5173` in your local browser.

Because it is the real `localhost`, hardcoded addresses, CORS rules, cookies and OAuth callbacks
behave as in local development.

- **`autoport-agent`** runs on the server. It notices which TCP ports your user opens and closes.
- **`autoport`** runs on your laptop. It starts the agent over SSH and forwards those ports.

There is no service to install on the server, no extra open port, and no root access needed.
Both sides run Linux, and the laptop needs OpenSSH.

## Install

You need a server that you can reach with `ssh <name>` without typing a password.

1. Build both programs. This needs Rust from [rustup](https://rustup.rs), and no C compiler:

   ```sh
   ./build-static.sh
   ```

   The agent is built for ARM64 and the client for x86_64. For other machines, change the targets
   in that script and in `rust-toolchain.toml`.

2. On the server, put the agent in `~/.local/bin`:

   ```sh
   install -D target/aarch64-unknown-linux-musl/release/autoport-agent ~/.local/bin/autoport-agent
   ```

3. Copy `target/x86_64-unknown-linux-musl/release/autoport` to the laptop, and try it there:

   ```sh
   ./autoport run
   ```

   Start a development server on the remote machine. Its address appears within about a second.
   Stop with Ctrl+C.

4. To keep it running in the background, now and after every login:

   ```sh
   ./autoport install
   ```

   This copies the program to `~/.local/bin` and adds a systemd user service. To update, run
   `install` again with the new version. `autoport uninstall` removes both.

## Use

```console
$ autoport list
Connected.
PORT     PROGRAM              ADDRESS
5173     node                 http://localhost:5173
8080     java                 http://localhost:18080
```

If another program on the laptop already uses a port, autoport adds 10000 to the number (then
20000, then 30000) and tells you. Here, 8080 became 18080.

## Settings

Settings are optional. They live in `~/.config/autoport/config.toml` on the laptop, and apply after
a restart (`systemctl --user restart autoport`).

```toml
host = "oracle-dev"     # the name you use with ssh
ports = "1024-32767"    # higher ports are mostly random and short-lived
skip = [5432, 6379]     # never forward these

[map]                   # always use this local port
3000 = 4000             # server port 3000 opens as localhost:4000
```

The values for `host` and `ports` are the defaults.

## Good to know

- Only ports of your own user are forwarded, and only if the program listens on `localhost` or on
  all addresses. Programs started with `sudo` are not included.
- Forwarded ports can only be reached from the laptop itself, not from its network.
- If autoport uses a port first, a local program that wants the same one fails to start. Add the
  port to `skip` or `map`.
- If a port and its alternatives are all in use, free one and restart the program on the server.
- VS Code can forward ports too. To leave it to autoport, set `remote.autoForwardPorts` to `false`
  there.

## If something does not work

Logs of the background service: `journalctl --user -u autoport`

| Problem | What to do |
|---|---|
| The login is refused only in the background | The service cannot ask for a passphrase. Load the key in `ssh-agent`, and make the agent known to services with `systemctl --user import-environment SSH_AUTH_SOCK`. |
| The identity of the server is unknown | Connect once with `ssh <name>` and check the fingerprint. |
| The agent is not installed | Repeat step 2. The file must be executable. |
| The server sent some other text | A shell startup file on the server, such as `~/.bashrc`, prints something. Make it do so only in interactive shells. |
| A port does not appear | Run `~/.local/bin/autoport-agent` on the server. It prints every port it finds. |

## Development

```sh
./check.sh   # formatting, lints, tests and documentation
```

The tests need OpenSSH, including its server (`sshd`). They start their own and do not touch yours.

- `crates/autoport-proto`: the messages between agent and client, described in
  [`docs/protocol.md`](docs/protocol.md)
- `crates/autoport-agent`: asks the kernel for listening sockets twice a second and sends changes
- `crates/autoport`: `planner.rs` decides what to forward, `ssh.rs` does it
- [`scenarios`](scenarios): the expected behaviour, as test data

`main` always passes the checks. Work happens on branches and is merged through pull requests.
Every pull request also builds both programs; download them from its CI run. Pushing a tag such as
`v0.1.0` publishes them as a release.
