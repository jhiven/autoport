# autoport

Start a development server on a remote machine and open it on your laptop as if it ran there:
`pnpm run dev` on the server, `http://localhost:5173` in your local browser.

Because it is the real `localhost`, hardcoded addresses, CORS rules, cookies and OAuth callbacks
behave as in local development.

- **`autoport-agent`** runs on the server. It notices which TCP ports your user opens and closes.
- **`autoport`** runs on your laptop. It starts the agent over SSH and forwards those ports.

There is no service to install on the server, no extra open port, and no root access needed.
Both sides run Linux on a 64-bit ARM or x86 processor, and the laptop needs OpenSSH.

## Install

You need a server that you can reach with `ssh <name>` without typing a password.

1. **On the server**, download the agent:

   ```sh
   curl -fL -o autoport-agent \
     "https://github.com/jhiven/autoport/releases/latest/download/autoport-agent-$(uname -m)"
   install -D autoport-agent ~/.local/bin/autoport-agent
   ```

2. **On the laptop**, download the client:

   ```sh
   curl -fL -o autoport \
     "https://github.com/jhiven/autoport/releases/latest/download/autoport-$(uname -m)"
   chmod +x autoport
   ```

3. Set the name that you use with `ssh`, and try it:

   ```sh
   mkdir -p ~/.config/autoport
   echo 'host = "my-server"' > ~/.config/autoport/config.toml
   ./autoport run
   ```

   Start a development server on the remote machine. Its address appears within about a second.
   Stop with Ctrl+C.

4. To keep it running in the background, now and after every login:

   ```sh
   ./autoport install
   ```

   This copies the program to `~/.local/bin` and adds a systemd user service. `autoport uninstall`
   removes both.

To update, download the new versions in the same way and run `./autoport install` again.

The programs are static, so they run on any Linux distribution.

## Use

`autoport watch` shows the ports live. Click an address to open it in your browser, or select it with
the arrow keys and press Enter. Clicking also works inside tmux. To select text with the mouse, hold
Shift.

`autoport list` prints them once. Its addresses are links, which most terminals open with a click or
Ctrl+click:

```console
$ autoport list
Connected.
PORT     PROGRAM              ADDRESS
5173     node                 http://localhost:5173
8080     java                 http://localhost:18080
```

If another program on the laptop already uses a port, autoport adds 10000 to the number (then
20000, then 30000) and tells you. Here, 8080 became 18080.

### Clicking links inside tmux

With `mouse on`, tmux receives the clicks. `autoport watch` works anyway. For links printed by
`autoport list` and other programs, use Ctrl+Shift+click, or add this to `~/.tmux.conf` to open them with a
plain click (tmux 3.4 or newer):

```tmux
bind -n MouseDown1Pane if -F "#{m:http*,#{mouse_hyperlink}}" { run -b "xdg-open #{q:mouse_hyperlink}" } { select-pane -t = ; send -M }
```

## Settings

Settings live in `~/.config/autoport/config.toml` on the laptop, and apply after a restart
(`systemctl --user restart autoport`).

```toml
host = "my-server"      # required: the name you use with ssh
agent = ".local/bin/autoport-agent"   # where it is on the server
ports = "1024-32767"    # higher ports are mostly random and short-lived
skip = [5432, 6379]     # never forward these

[map]                   # always use this local port
3000 = 4000             # server port 3000 opens as localhost:4000
```

Only `host` is required. The values for `agent` and `ports` are the defaults, and nothing is skipped
or mapped by default.

Everything else about the connection, such as the address, user, key or a jump host, comes from your
own `~/.ssh/config`.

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
| The agent could not be started | Repeat step 1. The file must be executable, and built for the processor of the server. |
| The server sent some other text | A shell startup file on the server, such as `~/.bashrc`, prints something. Make it do so only in interactive shells. |
| A port does not appear | Run `autoport-agent` on the server by hand. It prints every port it finds. |

## Development

Install Rust with [rustup](https://rustup.rs). It fetches the right version by itself, and no C
compiler is needed for the static programs.

```sh
./check.sh         # formatting, lints, tests and documentation
./build-static.sh  # both programs for ARM and x86, into dist/
```

The tests need OpenSSH, including its server (`sshd`). They start their own and do not touch yours.

- `crates/autoport-proto`: the messages between agent and client, described in
  [`docs/protocol.md`](docs/protocol.md)
- `crates/autoport-agent`: asks the kernel for listening sockets twice a second and sends changes
- `crates/autoport`: `planner.rs` decides what to forward, `ssh.rs` does it
- [`scenarios`](scenarios): the expected behaviour, as test data

`main` always passes the checks. Work happens on branches and is merged through pull requests.

To publish a release, set the new `version` in `Cargo.toml`, merge it, and push a tag with the same
number, such as `v0.1.0`. CI then builds and publishes the programs.

## License

[MIT](LICENSE)
