# autoport

Start a development server on a remote machine and open it on your laptop as if it ran there:
`pnpm run dev` on the server, `http://localhost:5173` in your local browser.

autoport has two programs:

- **`autoport-agent`** runs on the server. It notices which TCP ports your user opens and closes.
- **`autoport`** runs on your laptop. It starts the agent over SSH and forwards those ports.

There is no service to install on the server, no extra open port, and no root access needed.

## Development

Install Rust with [rustup](https://rustup.rs). It fetches the right version by itself.

```sh
./check.sh   # formatting, lints, tests and documentation
```

`main` always passes these checks. Work happens on branches and is merged through pull requests.

The two programs talk in plain text, described in [`docs/protocol.md`](docs/protocol.md).
