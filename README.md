# bash_injection (Rust)

Build on Linux with glibc, Rust 1.99.1 and Make. Run `make`, then start Bash with
`LD_PRELOAD=/path/libbash_injection.so bash`. For example,

```sh
AGENT_UUID=test-agent-123 AGENT_LOG="$HOME/bash-commands.jsonl" \
  LD_PRELOAD="$PWD/libbash_injection.so" bash -c '/bin/echo hello; sleep 0.2; /bin/false; ls /tmp >/dev/null'
```

Run `./test.sh` with Bash, GCC and Python 3. The test disables the echo and false
builtins after checking builtin exclusion so Bash resolves both through PATH.

Each loaded instance reads AGENT_UUID (default `unknown`) and AGENT_LOG
(default `/var/log/agents.log`). The process must be able to create or write
that path (e.g. `/var/log` needs root), otherwise logging silently fails. Use an absolute path.
Arguments may contain secrets. New files use mode 0600. The logger attempts one
O_APPEND write per JSON line and skips symlink destinations. Logging is best
effort, so file errors or short writes can lose data.

The parent reserves a shared slot before fork. The child publishes the basename
of argv[0] and space-joined remaining arguments before exec replaces its memory.
A terminal wait records exit code or terminating signal number. A failed exec
immediately records errno and suppresses duplicate reporting at wait. Retries
can produce multiple records. The UTC timestamp and monotonic elapsed milliseconds
start at slot reservation. Elapsed time includes any delay before reaping.

## Scope and limits

- Only observed fork/exec/wait sequences are covered. Builtins, direct shell
  replacement (including Bash final-command optimizations), raw syscalls,
  internal libc calls and posix_spawn can bypass these hooks. Descendants
  inheriting LD_PRELOAD may log their own children.
- vfork uses fork for stack safety, changing parent suspension and memory sharing.
  The clone wrapper passes shared-memory, thread and CLONE_PARENT calls through
  without tracking. This library targets ordinary Bash process creation.
- Each shared mapping has 256 slots. Unobserved waits can leave slots occupied.
  New children are skipped when full. Agent and command fields are limited to
  255 bytes each and joined arguments to 2047 bytes. Invalid UTF-8 bytes are
  escaped individually. Argument boundaries cannot be recovered from joined text.

## Development

The Rust 2024 cdylib uses only the libc crate. The constructor resolves the
original functions with RTLD_NEXT and creates a shared anonymous mapping.
The variadic clone hook uses Rust's VaList API. GCC is used only to compile
the integration test helper.

Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test`, then `make` and `./test.sh`. Make copies the release library
from `target/release/` into the crate directory.
