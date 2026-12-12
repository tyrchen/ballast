# Ballast

**English** · [简体中文](README.zh-CN.md) · [Website](https://tyrchen.github.io/ballast/) · [Releases](https://github.com/tyrchen/ballast/releases)

Ballast monitors memory pressure on Apple Silicon Macs. It lets local inference jobs and model tests share a memory budget across terminals. When a second job would exceed that budget, Ballast refuses to start it before it loads another copy of the weights.

On a 64 GiB Mac, the default budget is 40 GiB. Start one 36 GiB job and a second 36 GiB request will exit with code 75. **Only jobs launched through Ballast reserve space.** The budget uses your estimate and cannot cap actual memory allocations.

## Install

The [Apple Silicon archive](https://github.com/tyrchen/ballast/releases/tag/v0.1.1) targets macOS 13 and later, tested on macOS 27. It contains the CLI, the `ballastd` shortcut and a native pressure listener. The binaries are ad hoc signed and not notarized. If Gatekeeper blocks them, build from source.

```sh
V=0.1.1
ARCHIVE="ballast-v$V-aarch64-apple-darwin"
BASE="https://github.com/tyrchen/ballast/releases/download/v$V"
curl -fLO "$BASE/$ARCHIVE.tar.gz" &&
curl -fLO "$BASE/$ARCHIVE.tar.gz.sha256" &&
shasum -a 256 -c "$ARCHIVE.tar.gz.sha256" &&
tar -xzf "$ARCHIVE.tar.gz" &&
mkdir -p "$HOME/.local/bin" &&
cp -R "$ARCHIVE/bin/" "$HOME/.local/bin/"
export PATH="$HOME/.local/bin:$PATH"
ballast service install
ballast status
```

Keep `~/.local/bin` on your PATH. The login agent runs as your user and stores private state in `~/.ballast`. Automatic termination is off by default. macOS notification permissions determine whether alerts appear.

### Build from source

Install the Xcode command line tools, rustup and Python 3. The repository pins Rust in `rust-toolchain.toml`.

```sh
git clone https://github.com/tyrchen/ballast.git
cd ballast
make service-install
```

Use `make install` for binaries only. For a foreground session run `ballastd` with the login agent stopped. If the native listener is unavailable, the daemon polls the kernel.

## Try a reservation

```sh
ballast check --peak 36GiB
ballast run --peak 36GiB -- /bin/sleep 30
```

While the second command runs, repeat the check in a different terminal. On a 64 GiB Mac, it should report 4 GiB available. This demo reserves budget without allocating 36 GiB of RAM.

| Command | Purpose |
| --- | --- |
| `ballast status` | Show pressure, remaining budget, task IDs and PIDs |
| `ballast top --limit 5` | Rank processes by physical footprint |
| `ballast history --since 1h` | Inspect recent events, even offline |
| `ballast --json status` | Query the daemon from scripts |
| `ballast check --peak 512MiB` | Check current eligibility without reserving |
| `ballast run --peak 36GiB -- ./model-test --test-threads=1` | Reserve budget until the direct child exits |

Use positive integer MiB or GiB. Include all concurrent copies, caches and temporary buffers in your estimate. Keep tests that load a full checkpoint serial. If you use `gpu-slot`, acquire its lease before calling Ballast. A wrapper that exits while descendants are still running can release the reservation early.

The child normally determines the exit code. A refused request or offline daemon returns 75. After pressure rises, admission resumes after 30 seconds of normal pressure.

## Opt into stopping a job

The optional file `~/.ballast/config.yaml` accepts a smaller budget, notification preferences and trusted executable paths. This example is for a 64 GiB Mac.

```yaml
budgetMiB: 40960
notifications: true
allowedExecutables: []
```

Run `ballast config` to validate and `ballast service restart` to apply. To allow interruption, add the exact resolved path of a trusted native executable to the list and opt in for that invocation.

```sh
ballast run --peak 36GiB --on-pressure terminate -- /absolute/path/to/qwen4
```

Supported names are `qwen4`, `llama-cli`, `llama-bench`, `llama-server` and `golden_greedy` (including its Rust test suffix of 16 hex digits). Scripts, general interpreters and hard-linked files are ineligible.

At critical pressure, Ballast selects at most one authorized direct child per episode. Its measured footprint must reach 10% of physical memory. Ballast sends SIGTERM first. Passing `--allow-kill` separately permits SIGKILL after five seconds if pressure and identity checks still pass. Use only for retryable work. Forced termination can lose unsaved data.

## Service and recovery

- `ballast service status`, `stop`, `start` and `restart` manage the login agent. During an outage, supervisors keep waiting for their children and suspend automatic intervention.
- An unconfirmed reservation blocks new jobs. Check the original computation has ended before running `ballast resolve <ID> --confirm`. Live heartbeats or a known live PID prevent removal.
- `ballast service uninstall` removes the login agent and keeps local data and binaries. History is bounded by seven days, 8,192 events and 32 MiB. Keep the state directory private.
- For isolated development, set `BALLAST_HOME` to a private directory with mode 0700. The login agent always uses the default directory.

## Development

`make build` builds Rust. `make native` builds the Swift listener. Use `make lint`, `make test` and `make audit` for local checks. `make dist` packages the arm64 binaries and checksum.

[MIT license](LICENSE.md)
