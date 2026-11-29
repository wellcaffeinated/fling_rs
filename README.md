# fling

A Unix socket command relay. A **server** exposes a default-deny set of commands, gated by per-command argument rules. A **client** runs them with stdin/stdout/stderr and the exit code forwarded verbatim.

The typical use is cross-container: the server runs where the tool is installed, and other containers invoke it over a shared socket without ever holding the binary.

## Install

### Prebuilt binary

Static Linux (x86-64, ARM64) and macOS (Intel, Apple Silicon) builds, with checksums, are on the [releases page](https://github.com/wellcaffeinated/fling_rs/releases).

### From source

Requires Rust 1.85+ (edition 2024).

```sh
cargo build --release   # binary at target/release/fling
```

## Quick start

Server:

```sh
fling server --socket unix:/run/fling/fling.sock --config /etc/fling/config.toml
```

Client — three equivalent forms:

```sh
# 1. Symlinked by command name (preferred). The link name is the command.
ln -s /usr/local/bin/fling /usr/local/bin/mytool
FLING_SOCKET=unix:/run/fling/fling.sock mytool --flag arg

# 2. Explicit socket.
fling --socket unix:/run/fling/fling.sock mytool --flag arg

# 3. Implicit client mode: any first argument other than `server`.
fling mytool --flag arg
```

Anything that isn't `fling server` or `fling check` is client mode. To relay a command that is itself named `check`, use a symlink or `fling client check …`.

Check a config without running anything:

```sh
fling check --config /etc/fling/config.toml               # is the config valid?
fling check --config /etc/fling/config.toml mytool --flag  # would this be allowed?
```

See [Checking a config](#checking-a-config).

## Defaults

| Setting | Default | Where |
|---|---|---|
| Server socket | `unix:/run/fling/fling.sock` | `--socket` (the server does not read `$FLING_SOCKET`) |
| Client socket | `unix:/run/fling/fling.sock` | `--socket` > `$FLING_SOCKET` > default |
| Config file | `/etc/fling/config.toml` | `--config` |

Socket paths accept `unix:/path` or a bare `/path`. The server creates the socket's parent directory if it doesn't exist.

Symlink mode forwards every argument to the remote command, so it has no `--socket` flag; it reads `$FLING_SOCKET`, falling back to the default.

Per-command config defaults:

| Key | Default | Effect |
|---|---|---|
| `allow` | *(empty)* | Adds no permissions |
| `allow_args` | *(empty)* | Adds no permissions; with `allow` also empty, every invocation is denied |
| `sandbox` | *(unset)* | **Sandboxed** with no paths granted — set `sandbox = false` to opt out |
| `working_dir` | *(unset)* | Starts in the sandbox's own empty `/tmp`; nothing on the host is reachable by relative path |
| `sandbox.ro_bind` / `rw_bind` | *(empty)* | No host paths visible beyond the runtime image |
| `sandbox.proc` / `dev` | `true` | Private `/proc` and minimal `/dev` mounted |

Top-level settings:

| Key | Default | Effect |
|---|---|---|
| `warn_missing_bwrap` | `true` | Warn loudly at startup if `bwrap` isn't on `PATH` while commands are sandboxed |
| `strict` | `false` | Refuse to start if any rule could let extra arguments through — see [Strict mode](#strict-mode) |

## Config

```toml
[commands.mytool]
executable  = "/opt/mytool/bin/mytool"
working_dir = "/srv/work"           # optional; also grants access to it
allow       = ["--flag *", "--version"]

[commands.git]
executable = "/usr/bin/git"
allow      = ["status*", "log*"]    # `git push` is denied

[commands.convert]
executable = "/usr/bin/convert"
allow      = ["*"]                  # any arguments

[commands.calendar]
executable = "/usr/local/bin/calendar"
allow_args = [
    { args = [] },                                    # bare `calendar`
    { args = ["today"] },                             # exactly `calendar today`
    { args = [{ regex = '\d{4}(-\d{2})?' }] },        # `calendar 2019`, `calendar 2019-07`
    { args = ["--month", { regex = '\d{4}-\d{2}' }] }, # `calendar --month 2019-07`
]
```

### Access rules

Policy is **default-deny**: a command runs only if it is configured *and* its arguments match one of its rules. There are two kinds of rule, and a match against any single rule of either kind permits the invocation. The command name is never part of a rule; it is implied by the config key.

**`allow`: globs over the joined arguments.**

- Each pattern is matched against the arguments **joined by single spaces**.
- Syntax is [`globset`](https://docs.rs/globset): `*`, `?`, `[a-z]`, `{a,b}`. `*` matches any character, including spaces and `/`.

Because a glob sees one string, it can't tell where one argument ends and the next begins, so a wildcard can also let extra flags through (see [Gotchas](#gotchas)).

**`allow_args`: one rule per argument.**

Each entry is a table with an `args` list holding one rule per argument position:

- a plain string: the argument must be exactly that value;
- `{ regex = '…' }`: the *whole* argument must match the regex. It is always anchored at both ends, whether or not you write `^` and `$`.

An entry matches only if the request has exactly as many arguments as the entry has rules and each argument matches the rule in its position. A rule never sees more than one argument, so no rule can span an argument boundary. `args = []` permits running the command with no arguments.

The longer table form works too:

```toml
[[commands.calendar.allow_args]]
args = ["--month", { regex = '\d{4}-\d{2}' }]
```

Regex syntax is the Rust [`regex`](https://docs.rs/regex) crate's: no look-around and no backreferences.

**Both kinds** are compiled at startup, so a malformed glob or regex stops the server from starting. A command with neither `allow` nor `allow_args` denies everything.

Every denial returns the same message, whether the command is unknown or its arguments are disallowed, so the rules don't reveal which commands exist:

```
You are not authorized to execute this command
```

The client prints exactly that and exits 1. The server logs the specific reason to its own stderr.

#### Gotchas

`allow` patterns are matched as **plain text** against the arguments joined by single spaces. There is no path logic, no shell, and no notion of "one argument". That leads to a few surprises:

| You write | You might expect | What actually happens |
|---|---|---|
| `allow = ["/srv/data/*"]` | only files under `/srv/data` | also matches `/srv/data/../../etc/passwd` — it's text, not a path. **Use the sandbox for real containment.** |
| `allow = ["list*"]` | `list`, maybe one flag | any trailing text: `list --all --force …`. `*` spans spaces *and* `/` |
| `allow = ["list *"]` | `list` works | bare `list` is **denied** — the pattern demands that space |
| `allow = ["status"]` | `status` plus flags | only exactly `status`; `status --force` is denied |
| `allow = ["--filter [a-z]"]` | the literal text `[a-z]` | matches `--filter a` — brackets are a character class |
| `allow = ["/data/**"]` | deeper than `*` | identical to `/data/*`; `*` already crosses `/` |
| `allow = ["run"]` | covers bare `run` | zero arguments join to `""`, so bare `run` needs `allow = [""]` |

Three more, briefly:

- **Matching is case-sensitive.** `STATUS` does not match `status`.
- **There are no deny rules.** You can't allow `list*` *except* `list --secrets`; if a pattern matches, it's permitted.
- **A typo takes the server down.** Patterns compile at startup, so one malformed glob anywhere is a startup failure, not a per-command problem.

To match a literal `[`, `?`, `*` or `{`, escape it *and* use a TOML literal (single-quoted) string, or TOML will eat the backslash first:

```toml
allow = ['--filter \[a-z\]']    # correct: literal brackets
allow = ["--filter \[a-z\]"]    # wrong: TOML consumes the backslash
```

`allow_args` avoids the joined-text surprises, but has a few of its own:

| You write | You might expect | What actually happens |
|---|---|---|
| `{ args = ["list"] }` | `list` plus flags | only exactly `list`; the argument count must match |
| `{ args = [{ regex = 'x.*' }] }` | one argument starting with `x` | right, but `.` also matches spaces, tabs and NUL, so `x --force` *as one argument* is allowed. Use `[a-z0-9-]` style classes, or turn on [strict mode](#strict-mode) |
| `{ regex = "\d{4}" }` | four digits | a TOML error: in a double-quoted string `\d` is an invalid escape. Use single quotes: `'\d{4}'` |
| `{ regex = '^\d+' }` | a number prefix | the whole argument must be digits; anchoring is always on, at both ends |
| nothing for zero arguments | bare `calendar` works | denied; add `{ args = [] }` |

### Strict mode

Set `strict = true` at the top level and the server refuses to start unless every rule is one that cannot let extra arguments through:

- **`allow`** may contain only exact strings: a pattern containing any of `*`, `?`, `[`, `]`, `{`, `}` or `\` is refused.
- **`allow_args`** regexes may not be able to match any whitespace or control character (space, tab, newline, NUL, and the Unicode equivalents). Exact strings in `allow_args` are always fine.

```toml
strict = true

[commands.calendar]
executable = "/usr/local/bin/calendar"
allow      = ["today"]                                   # exact: fine
allow_args = [{ args = [{ regex = '\d{4}(-\d{2})?' }] }]  # digits and '-' only: fine
```

A refused config stops the server and lists every offending rule, naming the command:

```
strict mode refused 2 rule(s):
  command 'calendar': allow glob 'events *' contains '*'
  command 'calendar': allow_args[0] argument 1: regex '.+' can match '\0' (whitespace or control character)
```

**How the regex check works.** fling parses each regex into the regex crate's HIR (high-level intermediate representation, the parsed and simplified form the regex is compiled from). Every character a match can consume comes from a literal or a character class in that tree. `.`, `\S`, negated classes such as `[^-]`, and case-insensitive letters all appear there as explicit sets of characters. fling refuses the regex if any literal or class contains a forbidden character. The check is conservative: it may refuse a regex that could never actually match a forbidden character (for example a class inside a branch that can't match), but it never accepts one that can. Rewrite a refused regex with explicit classes such as `[0-9]`, `[a-z]` or `\w`.

Strict mode does not change what an exact `allow` string matches. `allow = ["events 2019"]` still matches the arguments joined by spaces, so it permits both `events 2019` and the single argument `"events 2019"`. Use `allow_args` when argument boundaries matter.

### Checking a config

`fling check` loads a config exactly as the server would, strict mode included, without running anything or opening a socket.

```sh
$ fling check --config config.toml
config OK: config.toml (3 command(s), strict)

$ fling check --config config.toml calendar 2019-07
allowed: calendar ["2019-07"] matched allow_args[2] = [{ regex = '\d{4}(-\d{2})?' }]

$ fling check --config config.toml calendar '2019 --x'
denied: arguments not permitted by access rules: calendar ["2019 --x"]
```

| Exit code | Meaning |
|---|---|
| `0` | Config is valid; with a command, the invocation is allowed |
| `1` | Config is valid but the invocation is denied |
| `2` | The config can't be read, doesn't parse, or is refused by strict mode |

Everything after the command name is checked as an argument, even if it looks like one of `check`'s own flags. `--config` defaults to `/etc/fling/config.toml`, as for the server. Unlike a client, `check` prints the specific denial reason, since whoever can run it can read the config anyway.

### Sandboxing

**Every command is confined by default.** Commands run through [bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`) in fresh mount/pid/user/network namespaces containing `/usr`, the runtime library directories, a fresh `/tmp`, `/proc` and `/dev` — and nothing else. A command with no `sandbox` section can read no host files at all, and starts in the sandbox's own `/tmp` — a fresh tmpfs, empty and writable, discarded when the command exits — so relative paths reach nothing on the host either. (A command with `sandbox = false` starts in `/` instead, since there the host's shared `/tmp` would be a poor default.)

Granting access is explicit:

```toml
[commands.cat]
executable = "/bin/cat"
allow      = ["*"]

[commands.cat.sandbox]
ro_bind = ["/srv/share"]     # read-only
rw_bind = ["/srv/uploads"]   # read-write
proc    = false              # default true
dev     = false              # default true
```

`cat /srv/share/notes.txt` works; `cat /etc/passwd` fails with *No such file* — the file isn't in the sandbox at all, independent of the glob rules.

Setting `working_dir` is itself a grant: the directory is bound read-only into the sandbox (unless an existing bind already covers it) and becomes the command's CWD.

To run a command unconfined, say so:

```toml
[commands.trusted]
executable = "/usr/bin/tool"
allow      = ["*"]
sandbox    = false           # full filesystem access
```

`bwrap` must be on the server's `PATH`. If it isn't while commands are sandboxed, the server warns loudly at startup and those commands fail rather than silently running unconfined; set `warn_missing_bwrap = false` to silence the warning.

**Root is not required.** bubblewrap is designed for unprivileged use: no setuid, no capabilities. Any host with unprivileged user namespaces enabled (the default on Debian, Ubuntu, Arch, Fedora — check `/proc/sys/user/max_user_namespaces`) needs nothing beyond `bwrap` on the server's `PATH`.

Nesting bwrap inside *another* sandbox is the fiddly case. A default-configured Docker container blocks the namespace syscalls via seccomp and blocks a fresh procfs mount via its masked `/proc`. That's a property of the outer container, not fling — see the smoke test below for the minimal workaround.

## Protocol

1. **Handshake** — one JSON line each way: client sends `{"cmd":"…","args":[…]}`, server replies `{"ok":true}` or `{"ok":false,"error":"…"}`.
2. **Streaming** — binary frames: `[1-byte channel][4-byte big-endian length][payload]`.

| Channel | Direction | Meaning |
|---|---|---|
| `0x01` | client → server | stdin chunk |
| `0x02` | client → server | stdin EOF |
| `0x11` | server → client | stdout chunk |
| `0x12` | server → client | stderr chunk |
| `0x13` | server → client | exit code (4-byte i32) |
| `0x14` | server → client | server error string |

All stdout/stderr frames precede the exit frame, which is terminal.

## Tests

```sh
cargo test
```

Covers basic relay, stdin forwarding, binary round-trips, exit codes, stderr separation, hyphenated args, 1 MB output, 10 concurrent clients, glob and per-argument rules, strict mode, `fling check`, symlink invocation, sandbox defaults, frame/handshake size limits, and survival under a connection flood.

### Docker smoke test

Two containers — a server and a client — sharing a socket:

```sh
docker compose -f docker/compose.yml up --build \
    --abort-on-container-exit --exit-code-from client
docker compose -f docker/compose.yml down -v
```

The client drives symlinked commands (`foo`, `relaycat`, `safecat`, `bar`) and asserts the access rules hold, including that sandboxed `safecat` reads its bound directory but not `/etc/passwd`. Exits 0 when every check passes.

The server container gets `security_opt: [seccomp=unconfined]` — *not* `privileged` — the minimal grant that lets bubblewrap create namespaces inside Docker. The demo commands also set `proc = false`, since Docker's masked `/proc` blocks mounting a fresh procfs unprivileged. Neither is needed on a normal host.
