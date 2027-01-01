# Shared scenarios

Each JSON file says what happens over time and what a client must do. Every client runs all of
them. To change shared behaviour, change a scenario first.

- `settings`: the port range, skipped ports, and fixed ports (`map`, from server port to local port).
- `steps`: in order of time. Each step runs every timer due up to and including `at_ms`, then does `do`.
- `ports`: the complete table after the step, by server port. `local` is the local port, `address`
  the server loopback address to connect to, and `program` may be `null`.
- `reports`: everything the client reported since the previous step, in order.

The table holds the addresses the client has assigned. It stays the same during a disconnect,
whether or not the client can keep its local ports open meanwhile.

| `do` | Meaning |
|---|---|
| `lines` | The agent sends these lines. The first ones on a new connection start with the version. |
| `disconnect` | The connection ended, or an attempt to connect failed. |
| `occupy`, `release` | Another local program takes or frees these local ports. |
| `wait` | Only time passes. |

| Report | Meaning |
|---|---|
| `moved` | The port got a different local number because its own was taken. |
| `no_free_port` | The port and all its alternatives are taken. |
| `fixed_port_busy` | The chosen local port is taken. |
| `malformed` | An invalid line was ignored. Reported once per connection. |
| `reconnect` | The client will connect again after this delay. |
| `stop` | The client stopped and needs the owner. |
