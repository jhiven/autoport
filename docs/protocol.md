# Autoport protocol, version 1

The agent writes this to its standard output, through SSH. Nothing is sent to the agent; when its
standard input closes, it exits. To see the protocol, run `autoport-agent` by hand.

## Lines

- UTF-8 text, one message per line, ended by a single newline (`\n`).
- At most **256 bytes** without the newline. A longer line is discarded up to its newline.
- Fields are separated by exactly one space. Control characters are not allowed.
- Text after the last newline, when the connection ends, is ignored.

## Messages

| Message | Meaning |
|---|---|
| `autoport <version>` | The protocol version. Always the first line, and sent once. |
| `open <port> <address> <program>` | A port is open. |
| `close <port>` | A port closed. |
| `ready` | The first full list is complete. Only changes follow. |
| `alive` | Sent every 60 seconds, so that a dead connection is noticed. |

- `<version>` is a whole number. This document describes version `1`.
- `<port>` is 1 to 65535, digits only.
- `<address>` is the server loopback address to connect to: `v4` for `127.0.0.1`, `v6` for `::1`.
  If a port works on both, the agent reports it once, as `v4`. Do not connect to `localhost`
  instead: on the server that name may mean `127.0.0.1` only.
- `<program>` is 1 to 32 characters from `A-Z a-z 0-9 . _ + -`, or `-` alone if unknown.
- `open` for a port that is already open replaces its address and program.
- `close` for a port that is not open has no effect.

## Example

```
autoport 1
open 5173 v4 node
open 5440 v4 -
ready
open 8080 v6 python3.12
close 5173
alive
```

## Rules for clients

1. If the first line is not a version line, stop and show it. Shell startup files that print text
   are the likely cause.
2. If the version is not supported, stop and say what to update: the client if the agent's version
   is higher, the agent if it is lower.
3. Ignore unknown message types without a report. New ones can then be added without a new version.
4. Ignore a malformed line, including a known message with missing or extra fields. Report it once
   per connection.
5. Treat every value as untrusted, and never pass one through a shell.

Changing the fields of an existing message needs a new version.
