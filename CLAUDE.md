# fling — developer notes

## Build & test

```sh
cargo build
cargo build --release

# cargo test can time out in this container on first run (dependency compilation).
# Preferred approach:
cargo test --no-run                          # compile tests
./target/debug/deps/integration-*[^.d] 2>&1 # run directly
```

If `cargo fetch` hasn't been run yet, do that first — crates.io downloads can be slow.

## Module layout

| File | Role |
|---|---|
| `src/main.rs` | Entry point. Two dispatch checks before clap: (1) symlink mode — if `argv[0]`'s basename isn't `fling`, that name is the command to relay and all args are forwarded; socket comes from `$FLING_SOCKET`. (2) implicit client mode — if `argv[1]` isn't one of `EXPLICIT_SUBCOMMANDS` (`server`, `check`) or `TOP_LEVEL_FLAGS`, the `--version`/`-V` pair clap answers itself), prepend `client`. The flag exemption is first-position only, so a relayed command's own `--version` still forwards. |
| `src/cli.rs` | clap structs. `Client` subcommand is internal; users omit it. `--socket` reads `$FLING_SOCKET` and defaults to `unix:/run/fling/fling.sock`. |
| `src/config.rs` | TOML config loading + `Config::authorize` (default-deny), which returns the command and the `MatchedRule`. Allow globs are compiled to a `globset::GlobSet` per command at load (fail-fast on bad patterns); `allow_args` entries are compiled via `rules.rs`; with `strict = true`, `strict.rs` vets every rule before the config is returned. Resolves the `sandbox` key (absent → on; `false` → off; table → settings). Read once at startup, wrapped in `Arc<Config>`. |
| `src/rules.rs` | `allow_args` entries (`ArgPattern`): one `ArgRule` (exact string or anchored regex) per argument position. |
| `src/strict.rs` | Strict-mode checks: `allow` globs must contain no glob metacharacter; `allow_args` regexes must not be able to match whitespace/control chars (checked on the regex-syntax HIR). |
| `src/check.rs` | `fling check`: loads the config like the server, then reports validity or whether one invocation is allowed and by which rule. Never runs anything or opens a socket. Exit 0 allowed/valid, 1 denied, 2 config error. |
| `src/sandbox.rs` | `build_command` — returns the `tokio::process::Command` to spawn, wrapping it in `bwrap` unless the command sets `sandbox = false`. Also `bwrap_on_path` for the startup warning. |
| `src/protocol.rs` | Wire format: `read_frame`/`write_frame` for binary frames, `read_json_line`/`write_json_line` for the handshake. |
| `src/server.rs` | Accept loop + per-connection handler. Each connection spawns 4 tasks (A: stdin relay, B: stdout, C: stderr, D: socket writer). |
| `src/client.rs` | Connects, sends request, relays stdin (task), receives output frames (task). |
| `tests/integration.rs` | Integration tests. Each test starts a real server subprocess and exercises the full binary. `start_with_rules` sets per-command allow globs. |
| `docker/` | Two-container smoke test (`compose.yml`, `Dockerfile`, `config.toml`, `smoke.sh`). |

## Access-rule model

- **Default-deny**: a request is authorized only if `config.commands` contains the command name *and* either one of its `allow` globs matches the space-joined arguments or one of its `allow_args` entries matches the arguments one by one. See `Config::authorize`.
- **Rules match args only** — the command name is implied by the config key. `allow = ["*"]` permits any arguments; with both `allow` and `allow_args` absent/empty, everything is denied.
- Globs use the `globset` crate (`*`, `?`, `[...]`, `{a,b}`); `*` matches across `/` (literal_separator defaults off). Compiled at load.
- `allow_args` entries need exactly one rule per argument (`args = []` for none). A regex rule is compiled as `\A(?:source)\z`, but only after `source` compiles on its own — otherwise `x)|(.*` would close the group and escape the anchors. Keep that order.
- **Strict mode** (`strict = true`) is a load-time refusal, never a runtime check: the server won't start, and `fling check` exits 2. The regex check walks the HIR and refuses any literal or class containing a `\s`/`\p{Cc}` character; it may falsely refuse but must never falsely accept. Bytes ≥ 0x80 in `(?-u)` classes are refused because they can be part of a UTF-8 whitespace character.
- **Uniform denial**: `Config::authorize` returns a detailed `Err` reason which the server logs to its own stderr (`fling: denied: …`), but the client only ever receives `"You are not authorized to execute this command"` via `ServerAck{ok:false}`. The client prints that message verbatim (no `fling:` prefix) and exits 1. Don't leak the specific reason to the client.

## Sandboxing

- **On by default.** Every command is spawned via `bwrap` unless it sets `sandbox = false`; a `[commands.<name>.sandbox]` section (`ro_bind`/`rw_bind` lists, plus `proc`/`dev` bools that default true) only configures it. See `src/sandbox.rs`. Only `/usr`, runtime lib dirs, `/tmp`, optionally `/proc`+`/dev`, and the bound paths are visible; namespaces (incl. network) are unshared.
- **CWD is never inherited.** With no `working_dir`, a sandboxed command starts in `/tmp` — the sandbox's own fresh tmpfs, empty and writable — and an unsandboxed one starts in `/` (deliberately *not* the host's shared, world-writable `/tmp`). Setting `working_dir` implicitly ro-binds that path into the sandbox (skipped if an existing bind already covers it, so an `rw_bind` isn't clobbered).
- If `bwrap` isn't on `PATH` while any command is sandboxed, the server prints a loud startup warning (silence with top-level `warn_missing_bwrap = false`). Sandboxed commands then fail at spawn — they never fall back to running unconfined.
- This is how a relayed `cat` is confined to a directory: the unbound files don't exist in the sandbox, independent of the glob rules.
- **No root needed**: bwrap sandboxes unprivileged on any host with unprivileged user namespaces enabled (the distro default). The fiddly cases are nesting inside another restricted sandbox: Docker's default seccomp blocks the `CLONE_NEWUSER` syscalls and its masked `/proc` blocks a fresh procfs mount. Hence the smoke test uses `security_opt: [seccomp=unconfined]` (not `privileged`) and `proc = false` on the demo command — both only needed because of the outer Docker container.

## Resource limits

All four are defensive defaults against a hostile client; none are configurable:

- `protocol.rs`: `MAX_FRAME_PAYLOAD` and `MAX_HANDSHAKE_BYTES` (1 MiB each) bound allocations driven by peer-controlled lengths. Peers chunk at 8 KiB.
- `server.rs`: `HANDSHAKE_TIMEOUT` (10s) drops connections that never speak; `MAX_CONNECTIONS` (128, a `Semaphore`) bounds concurrent connections and hence child processes.
- The accept loop **must not** propagate errors — fd exhaustion has to stay transient. Log, back off `ACCEPT_BACKOFF`, continue.

## Protocol invariants

- **Handshake first**: one JSON line each direction before any binary frames.
- **Ordering**: server always sends all `Stdout`/`Stderr` frames before the `Exit` frame. The client relies on this for correct output capture.
- **Exit is terminal**: after sending `Exit` or `Error`, the server closes the connection.
- **Stdin EOF**: client sends `CH_STDIN_EOF` (0x02) when its stdin closes. Server closes the child's stdin pipe on receipt.

## Concurrency model (server, per connection)

```
socket ReadHalf → Task A (stdin relay) → child stdin pipe
child stdout   → Task B → mpsc tx_b ─┐
child stderr   → Task C → mpsc tx_c ─┴→ Task D (writer) → socket WriteHalf
```

Tasks B and C drop their `tx` clones when done; Task D exits when the channel drains. After `join!(B, C, D)`, the server aborts Task A and sends the Exit frame directly.

**Cancellation**: that join is raced against `client_hung_up`, which watches a dup of the socket fd. If the client goes away first, `terminate` SIGTERMs the child's process group (children run with `process_group(0)`), SIGKILLs after `TERMINATE_GRACE` (2s), and aborts the relay tasks. Only a *full* close counts (`EPOLLHUP` → tokio `is_write_closed`): a client whose stdin ended has half-closed the socket and is still waiting for output, so socket EOF alone must never cancel. Sandboxed commands never see the SIGTERM — bwrap doesn't forward signals, so it dies and `--die-with-parent` SIGKILLs the command. `kill_on_drop(true)` is the backstop for early returns.

## Integration test design

- Each test gets a unique socket path and config file (`/tmp/fling-test-{id}.*`).
- `TestServer::start` waits for readiness by **connecting**, not just checking file existence — the socket file appears during `bind()`, before `accept()` is running.
- Tests run in parallel by default; the connection-based readiness check makes this safe.

## Common pitfalls

- **Don't check socket file existence for readiness** — use an actual connect attempt (see `TestServer::start`).
- **`std::process::exit` in client main** — intentional, propagates the remote exit code exactly. Don't replace with `?` propagation. **But** because `process::exit` does *not* flush, the client's output task must `flush()` tokio stdout/stderr before returning, or relayed output is intermittently truncated (was a real, load-dependent bug).
- **Stale socket files** — server calls `remove_file` at startup. If the server crashes without cleanup, restart removes it automatically.
- **Edition 2024** — this project uses Rust 2024 edition (requires rustc ≥ 1.85).
