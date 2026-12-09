# Embedded Logging, Tracing & Host Diagnostic Tools

## Architectural Purpose
<!-- bot-review: workflow-only -->
To provide deterministic, zero-allocation structured telemetry on embedded targets and robust host tooling for real-time firmware debugging, filesystem inspection, and RTT tracing.

---

## Core Invariants

### 1. Embedded Logging & Deferred `.elf` String Formatting (`deferred-strings`)
<!-- bot-review: id=LOGGING.DEFERRED_STRINGS -->
* **defmt Instrumentation**: Instrument all async tasks, controller loops, state machine transitions, and application entry points using `defmt` logging macros (`defmt::info!`, `defmt::debug!`, `defmt::warn!`, `defmt::error!`) for startup, heartbeat ticks, and command processing.
* **Default `deferred-strings` Feature & Bringup Fallback**: Target crates (`platform`, `rp2040`, `peripheral`, `controller`, `board`, `cat_detector`) enable `deferred-strings` by default (`default = ["deferred-strings"]`). Under `deferred-strings`, all CLI responses, help menus, ASCII banners, error strings, and target panics are interned into the unallocated `.defmt` `0 (INFO)` section of the `.elf` file (`VMA = 0`, zero target `.rodata` bytes, zero `core::fmt` symbols in `.text`). Passing `--no-default-features` during new-architecture bringup cleanly falls back to plain UTF-8 `core::fmt::Write` CLI output and `PanicInfo::message()` SRAM crash formatting without code changes.
* **Deferred CLI & Error Primitives (`platform::cli`)**:
  * Use `platform::cli_writeln!(writer, "fmt ...", args...)` instead of `core::writeln!` in CLI handlers and welcome banners. On target with `deferred-strings`, this emits a `defmt::println!` frame (`frame.level().is_none()`), which `tools/host_cli` decodes directly into `HostCliEvent::CliOutput` lines without leaking into `HostCliEvent::Defmt`.
  * Use `platform::cli::DefStr` (`platform::def_str!("...")` / `platform::def_err!("...")`) for static CLI error messages (`defmt::Str` 16-bit symbol index on target, `&'static str` on host/fallback), `platform::cli::RuntimeStr` for dynamic runtime UTF-8 slices (e.g. `fs ls`), and `platform::target_panic!("...")` (`defmt::panic!` under `deferred-strings`, `core::panic!` on host/fallback).
  * `CrashDump::revision_hash` (`env!("GIT_HASH")`) remains stored directly in the CBOR crash header (`7–8` bytes) with zero-`fmt` filename generation via `platform::panic_handler::format_crash_filename`.
* **AST String-Formatting Validator (`tools/validation/validate_string_formatting.py`)**: Enforced automatically by `./tools/verify.py` (`tree-sitter-rust`):
  1. Forbids target `core::fmt` macros (`write!`, `writeln!`, `format!`, `format_args!`, `print!`, `println!`), `core::fmt::Write` imports, un-gated `impl Debug` / `Display` or `#[derive(Debug)]`, `.expect("...")`, and raw `panic!("...")`.
  2. Forbids `defmt::Debug2Format` and `defmt::Display2Format` on target (derive or implement `defmt::Format` instead).
  3. Forbids target `Result<T, &str>` / `Result<T, &'static str>` and raw `Err("...")` literals.
  4. Validates compile-time string literals, `defmt-parser` format specifiers (`{=u8:02x}`, `{:#04x}`, `{=istr}`, etc.), and exact placeholder-to-argument arity across all `defmt`, `tracing`, `cli_writeln!`, `def_str!`, and `def_err!` invocations.

### 2. Consolidated Tracing Facade & Domain-Scoped Trace Modes
<!-- bot-review: id=LOGGING.TRACING_FACADE -->
* **Platform Facade**: Always use the consolidated tracing facade module `use crate::tracing;` (which re-exports `platform::tracing`).
* **No External Tracing Crate**: Do NOT import the standard crates.io `tracing` crate directly in target code, as it requires dynamic heap allocation (`alloc`) and runtime string buffers incompatible with bare-metal `no_std` constraints.
* **Instrument Skip Rules & Domain Tagging**: When annotating methods with `#[tracing::instrument]`, do NOT list `self` in the `skip(...)` attribute. Annotate sensor peripheral/controller methods with `#[tracing::instrument(domain = "sensor")]` (and future audio paths with `domain = "audio"`) so `PERF` mode (`--features trace-perf`) captures all non-sensor execution spans and CPU usage while excluding sensor spans, whereas `SENSOR` mode (`--features trace-sensors`) emits real-time measured sensor reports only (`platform::tracing::trace_sensor_report`) with zero span overhead.
* **Target Selection, `TRACE` Tab & External Viewers (`Perfetto` vs `Rerun`)**: `tools/host.py` embeds `FirmwareTraceMode` (`None`, `Sensor`, `Perf`, `Audio`) in `.program_metadata`, streams structured `HostCliEvent::Trace` records into the **`TRACE`** workstation tab (with a separate hovering bottom playback/zoom/filter trackbar), exports `.csv` and `.perfetto.json` files to disk, opens **`PERF`** traces in `ui.perfetto.dev` (**🚀 Open in Perfetto**), and streams **`SENSOR`** / **`AUDIO`** traces directly into Rerun via `rerun-sdk` (**🚀 Open in Rerun** / `python tools/host.py trace open-rerun`).

### 3. Host Diagnostic & Debugging Tooling
<!-- bot-review: workflow-only -->
* **Filesystem Inspection (`tools/host_fs` / `cargo host-fs`)**: Host-based Flash filesystem debugging, sequential storage inspection, directory tree walks, and raw partition read/write operations must be performed using `tools/host_fs`:
  ```bash
  # List files in sequential flash storage:
  cargo host-fs --elf target/thumbv6m-none-eabi/debug/cat_detector_app ls

  # Export telemetry to CSV:
  cargo host-fs --elf target/thumbv6m-none-eabi/release/cat_detector_app export-telemetry telemetry.csv

  # Decode crash logs:
  cargo host-fs --elf target/thumbv6m-none-eabi/release/cat_detector_app crash-log
  ```
* **Console Bridge & Multi-Transport Wire Protocol (`tools/host_cli` / `cargo host-cli`)**: Host-based interactive CLI shell interaction, multiplexed COBS+CRC16 wire protocol streaming (`--transport auto|swd|uart|ble`, `--streams all|defmt|cli`), `defmt` decoding, runtime MTU negotiation (`--mtu`), structured NDJSON event streaming (`--json-events`), and live event tracing must be performed using `tools/host_cli`:
  ```bash
  # Direct SWD wire protocol console (`_XER_WIRE` wrapping `_SEGGER_RTT`):
  cargo host-cli --elf target/thumbv6m-none-eabi/debug/cat_detector_shell

  # Subscribe only to `defmt` logs or negotiate a custom runtime MTU:
  cargo host-cli --elf target/thumbv6m-none-eabi/debug/cat_detector_shell --streams defmt --mtu 512

  # Attach concurrently to active host_debug non-halting memory bridge (:50000):
  cargo host-cli --gdb-bridge 127.0.0.1:50000 --elf target/thumbv6m-none-eabi/debug/cat_detector_shell

  # Dump raw `_XER_WIRE` and wrapped `_SEGGER_RTT` control blocks from SRAM:
  cargo host-cli --elf target/active_target.elf --dump-wire

  # Query current target firmware boot status across any binary without resetting:
  cargo host-cli boot-status --elf target/active_target.elf --json
  python tools/host.py boot-status --json

  # Forward wire defmt + CLI output to a dedicated log file instead of terminal stdout:
  cargo host-cli --elf target/active_target.elf --log-file target/logs/rtt_session.log
  ```
* **Target GDB Server, Symbol Resolver & USB Probe Status (`tools/host_debug` / `cargo host-debug`)**: Subcommand CLI (`serve`, `resolve`, `probe-status`) providing the dual-core `probe-rs` GDB RSP server (`:3333` Core 0, `:3334` Core 1), `:50000` non-halting RTT bridge, DWARF breakpoint resolution, and non-resetting USB probe availability inspection managed by `tools/host.py`:
  ```bash
  cargo host-debug serve --elf target/thumbv6m-none-eabi/debug/cat_detector_shell --gdb-core0-port 3333 --gdb-core1-port 3334 --log-file target/logs/host_debug.log
  cargo host-debug resolve --elf target/thumbv6m-none-eabi/debug/cat_detector_shell Reset_Handler app/src/cat_detector_shell.rs:102
  cargo host-debug probe-status --json
  ```
* **Host Daemon, Per-Stream Log Files & Live Target Synchronization (`tools/host.py`)**:
  `tools/host.py` automatically forwards each host/target stream into its own ANSI-sanitized log file under `target/logs/` (override via `--log-dir <DIR>`) rather than multiplexing raw probe/RTT output onto stdout/stderr:
  * `target/logs/host_daemon.log` — Daemon lifecycle, build/flash/sync progress, and `host_cli` stderr diagnostics.
  * `target/logs/host_debug.log` — `host_debug` GDB RSP lifecycle events (`--log-file`) and `probe-rs` SWD diagnostics.
  * `target/logs/target_defmt.log` — Decoded target `defmt` log frames.
  * `target/logs/target_cli.log` — Interactive target `shell>` commands and responses.
  * `target/logs/host_fs.log` — Flash filesystem (`host_fs`) command transcripts.
  ```bash
  # Launch workstation daemon:
  python tools/host.py --target thumbv6m-none-eabi --package cat_detector --bin cat_detector_shell --release

  # Trigger incremental compilation, probe-rs flashing, and RTT reconnection without daemon restart:
  python tools/host.py sync

  # Inspect per-stream log file paths or tail specific streams cleanly:
  python tools/host.py logs
  python tools/host.py logs --stream debug --lines 30

  # Query sync status:
  curl -s http://127.0.0.1:8899/api/sync/status
  ```
* **Target Flashing & Automated Bringup**:
  ```bash
  # Flash diagnostic shell via probe-rs:
  probe-rs download target/thumbv6m-none-eabi/debug/cat_detector_shell --chip RP2040

  # Flash production application:
  cargo run --target thumbv6m-none-eabi --package cat_detector --bin cat_detector_app

  # Execute automated target device test & bringup suites (or --debug for VS Code debugpy attach):
  conda run -n firmware-env python tools/host.py test
  conda run -n firmware-env python tools/host.py test --stress-runs 10
  conda run -n firmware-env python tools/host.py test -k tof_proximity --debug
  conda run -n firmware-env python tools/host.py test --script tools/device_tests/suites/test_cat_detector_bringup.py --manual
  ```
  See [CLI Tools, Flashing, Host Daemon & Verification Workflows](cli_and_workflows.md#6-interactive-symbolic-test--target-debugging-vs-code) for full VS Code `debugpy`, `CodeLLDB`, `node --test`, `probe-rs`, and `Cortex-Debug` symbolic debugging configurations.
* **VCS Workstation & Issue Matrix (`tools/forge.py`)**: Smartlog DAG inspection, commit splitting/combining, code reviews, and worm tracking are conducted via `tools/forge.py` (System Shock 2 - Xerxes workstation). Launch via `python tools/forge.py` (native pywebview desktop window), `python tools/forge.py --eel` (Chromium app mode), or `python tools/forge.py --no-browser` (headless).

---

## 4. Multi-Transport Wire Protocol (`_XER_WIRE` Wrapping `_SEGGER_RTT`, UART & BLE)
<!-- bot-review: workflow-only -->

The firmware and `tools/host_cli` communicate over a unified `0x00`-delimited **COBS + `CRC-16-CCITT`** packet-multiplexed wire protocol (`::wire` workspace crate in `platform/src/wire/`), driven by stream descriptors (`[[boards.<board>.streams]]` in `board/board.toml`) emitted into `.program_metadata_elf` (**0 B** target Flash, exact compile-time `[u8; ELF_METADATA_LEN]` sizing). By default, `::wire` binds a zero-SRAM `DummyWireEndpoint` (`DUMMY_WIRE_ENDPOINT`); when `"swd"` is selected in `board.toml` `streams` and `wire/swd-rtt` is enabled, `generated_board.rs.jinja` emits `::wire::declare_swd_rtt_transport!` + `init_wire_runtime()` (`platform/src/wire/rtt.rs`) so `_XER_WIRE` wraps `_SEGGER_RTT` Channel 0 Up (`36,864` B) and Down (`512` B) in target SRAM, while pure byte pipes (`BytePipeWireTransport` for serial UART and BLE GATT NUS) carry the exact same COBS+CRC16 packets and in-band `WireControlOp` control frames (`StatusSnapshot`, `QueryStatus`, `NegotiateMtu`, `MtuAck`, `Ping`, `PingAck`):

* **Backward-Compatible External SEGGER RTT Fallback (`--no-default-features`)**: When `deferred-strings` is disabled for new-MCU bringup, `_SEGGER_RTT` Channel 0 (`"Terminal"`) remains directly usable by standalone SEGGER RTT clients: printable UTF-8 CLI lines are emitted inside COBS frames on Channel 0 Up, and raw unframed ASCII commands typed on Channel 0 Down bypass COBS framing into `CLI_RX_QUEUE`, while `0x00`-prefixed `host_cli` frames continue to decode as CRC-verified multiplexed packets on the same ring!
* **Dynamic Runtime MTU Negotiation (`WireControlOp::NegotiateMtu` -> `MtuAck`)**: Stream payloads default to `DEFAULT_INITIAL_WIRE_MTU = 244` B (matching BLE Data Length Extension) and can be dynamically renegotiated at runtime (`16..=512` B via `--mtu <BYTES>`, and up to `4096` B for future OTA/bulk streams), transparently fragmenting larger frames via `WIRE_FLAG_MORE`.

### Overview Table

| # | Handshake | Shared State / Channel | Producer -> Consumer | Purpose |
| :--- | :--- | :--- | :--- | :--- |
| **1** | **Pre-Reset Wipe & `.data` Descriptor Verification** | `_XER_WIRE` (`32 B`) + `_SEGGER_RTT` (`96 B`) + ELF `.data` | Host (`--reset`) <-> `cortex_m_rt::Reset` | Prevents latching stale pre-reset SRAM ring-buffer pointers when switching binaries or resetting |
| **2** | **Control-Flag Sideband & In-Band `StatusSnapshot`** | `_SEGGER_RTT.down_channels[0].flags` + `WIRE_FLAG_CONTROL` | Target MCU -> Host (`host_cli`) | Encodes SEGGER mode (`[1:0]`), `RTT_SHELL_IDLE_FLAG` (`[8]`), `TargetBootState` (`[10:9]`), and 16-bit idle `epoch` (`[31:16]`) on SWD and in-band `StatusSnapshot` frames across UART/BLE |
| **3** | **Universal Boot-Readiness (`TargetBootState`)** | `flags[10:9]` / `StatusSnapshot` (`Reset` / `Booting` / `Ready` / `Faulted`) | All target binaries -> `BootStatusPoller` / `boot-status` CLI | Signals boot completion (or panic fault) uniformly across every firmware binary (`cat_detector_app`, `cat_detector_shell`, `carrier_board_shell`) |
| **4** | **Interactive Shell Idle & Prompt Epoch** | `flags[8]` + `flags[31:16]` + Up/Down pipes & reassembly empty | `::wire::run_shell_loop!` -> `ShellIdlePoller` | Emits `HostCliEvent::ShellIdle { epoch }` strictly once per prompt cycle after all TX/RX ring buffers and `WIRE_FLAG_MORE` fragments drain |
| **5** | **Atomic COBS Frame Enqueue, Echo Cancellation & `CommandCompleted`** | `_SEGGER_RTT` Channel 0 Up/Down (`"Terminal"`) | Bidirectional (`host_cli` <-> `ShellController`) | Whole-frame atomic SPSC enqueue (`try_write_frame_atomic`), dual-core `SIO.SPINLOCK30`/`31` + `SeqCst` barriers, host echo cancellation, and post-`await` command completion |
| **6** | **SWD Bridge Multiplexing & GDB Step-Priority Yielding** | TCP `:50000` (`m`/`M`/`X` RSP) + `gdb_priority_until_ms` | `host_debug` (`:3333`/`:3334` <-> `:50000`) | Shares one USB SWD session between dual-core GDB and `host_cli` while yielding `:50000` polls during active GDB single-stepping |

### `_SEGGER_RTT.down_channels[0].flags` Bitfield Layout (`platform/src/wire/status.rs`)

Bits `0..=1` are reserved by the SEGGER RTT specification for the ring-buffer blocking mode (`MODE_NON_BLOCKING_TRIM = 1`). Upper bits (`2..=31`) are ignored by standard SEGGER RTT readers and carry atomic single-writer (MCU `Release`) / single-reader (host SWD) lifecycle state:

```text
 31                           16 15     11 10          9      8  7           2 1       0
+-------------------------------+---------+-------------+------+--------------+---------+
|   16-bit Wrapping Idle Epoch  | Reserved| Boot State  | Idle |   Reserved   | RTT Mode|
|     (RTT_SHELL_EPOCH_SHIFT)   |  (0)    | (0..=3)     | Flag |     (0)      | (0..=2) |
+-------------------------------+---------+-------------+------+--------------+---------+
```

* **`bits [1:0]` (`RTT_CHANNEL_MODE_MASK = 0x3`)**: SEGGER RTT channel mode (`1 = MODE_NON_BLOCKING_TRIM`). Preserved across all flag updates.
* **`bit [8]` (`RTT_SHELL_IDLE_FLAG = 1 << 8`)**: `1` when `::wire::run_shell_loop!` has drained `down_channels[0]` and is parked on `CLI_SIGNAL.wait().await`; cleared to `0` immediately upon waking to process bytes or run an async command.
* **`bits [10:9]` (`RTT_BOOT_STATE_MASK = 0x3 << 9`, `TargetBootState`)**:
  * `0` (`Reset`): Initial zeroed / pre-init state prior to task entry.
  * `1` (`Booting`): Bootstrap task entered; `Board::init` and peripheral/controller setup in progress.
  * `2` (`Ready`): All board peripherals and Core 0 / Core 1 tasks initialized (`::wire::run_control_loop()` or `::wire::run_shell_loop!` entered).
  * `3` (`Faulted`): Asserted immediately on panic entry inside `platform::panic_handler::handle_panic_with_sizes` (also clears `RTT_SHELL_IDLE_FLAG`).
* **`bits [31:16]` (`RTT_SHELL_EPOCH_SHIFT = 16`)**: Unsigned 16-bit wrapping counter incremented (`wrapping_add(1)`) on every `!was_idle -> idle` transition so the host distinguishes consecutive prompts even when no console text was printed.

### Detailed Handshake Walkthroughs

#### 1. Pre-Reset Control-Block Wipe & ELF `.data` Verification (`tools/host_cli/src/transports/swd.rs`)
On warm resets or cross-binary reflashes (e.g., switching from `cat_detector_app` to `cat_detector_shell`), SRAM retains the previous image's `"SEGGER RTT"` header during the ~5–30 ms window while RP2040 `boot2` and `cortex_m_rt::Reset` copy `.data` from XIP Flash into SRAM. To eliminate stale-pointer races:
1. When `--reset` is requested, `host_cli` halts Core 0, writes `RTT_RESET_WIPE_BYTES` (`96` zero bytes) over `_SEGGER_RTT` in SRAM (`core.flush()`), and then issues `core.reset()` + `core.run()`.
2. `parse_rtt_channels` rejects `_SEGGER_RTT` (retrying every `100 ms`) until:
   - Bytes `[0..10]` match `b"SEGGER RTT"`.
   - `max_up_channels` (`1..=16`) and `max_down_channels` (`<= 16`) are within bounds and every named channel has a non-null `buffer_ptr` and `0 < size <= 1 MiB`.
   - When `_SEGGER_RTT` resides in an initialized ELF `.data` section (`read_elf_addr`), the live SRAM channel `(name_ptr, buffer_ptr, size)` words match the compiled ELF's `.data` descriptors byte-for-byte.

#### 2. Universal Firmware Boot-Readiness Handshake (`TargetBootState` & `boot-status`)
Every firmware binary calls `init_wire_runtime()` + `::wire::set_boot_state(TargetBootState::Booting)` at task start and enters either `::wire::run_control_loop().await` (noreturn control loop for headless apps) or `::wire::run_shell_loop!` (interactive CLI shells), which transition `TargetBootState` to `Ready` and service in-band `WireControlOp` control frames:
* **Streaming (`host_cli --json-events`)**: `BootStatusPoller` inspects the same `down_channels[0].flags` word read on each poll tick (zero extra SWD transactions) and emits `{"event": "boot_status", "state": "ready", "boot_ready": true, ...}` whenever `TargetBootState` changes. `DaemonRunner.start_rtt_streaming` unblocks `boot_ready_event` directly from `boot_status` / `shell_idle` without inspecting binary names.
* **On-Demand CLI / HTTP (`boot-status`)**: `cargo host-cli boot-status --elf target/active_target.elf --json` and `python tools/host.py boot-status --json` (`GET /api/boot_status`) read `_SEGGER_RTT.down_channels[0].flags` non-intrusively (via `--gdb-bridge` when `host_debug` is active, or direct SWD `probe-rs` without resetting).

#### 3. Interactive Shell Idle, Echo Cancellation & Async Command Completion
Interactive CLI commands (`python tools/host.py cli <cmd>` and the workstation **CLI** console) combine three coordinated signals so multi-line async hardware commands never race or truncate output:
1. **Down-Channel Write & Echo Cancellation**: `host_cli` writes `<cmd>\n` into `down_channels[0]` (advancing `write` modulo `size`) and records the normalized `\r\n` bytes in `sent_buffer`; `cancel_echo` strips target `embedded-cli` character echo from `up_channels[1]` before `CliChunkParser` emits `HostCliEvent::CliOutput` lines (discarding `\x1b[2K` prompt redraws).
2. **Post-`await` `CommandCompleted` Event (`defmt` Up 0)**: When a command is dispatched, `embedded-cli` clears its prompt (`\x1b[2K`) *before* `ShellController::execute_pending().await` runs. `ShellController` logs `command execution succeeded` (or `command execution failed: <err>`) over `defmt` strictly *after* the async handler finishes, which `host_cli` emits as `HostCliEvent::CommandCompleted { success, error, device_ts }`.
3. **Post-Drain `ShellIdle` Epoch (`flags` on Down 0)**: Once `execute_pending().await` returns and `run_rtt_shell_loop!` re-parks on `RTT_SIGNAL.wait().await`, the target sets `RTT_SHELL_IDLE_FLAG` with `epoch + 1`. `ShellIdlePoller` waits until `cli_up.is_empty()`, `defmt.is_empty()` (for deferred `defmt::println!` CLI output), and `cli_down.is_empty()` all hold before emitting `HostCliEvent::ShellIdle { epoch }`, guaranteeing `DaemonRunner._collect_cli_output` has already consumed every trailing output line.

#### 4. Dual-Core `defmt` Serialization & `:50000` GDB Step-Priority Yielding
* **Dual-Core `defmt` Memory Barrier (`platform/src/telemetry/logger.rs`)**: On asymmetric/symmetric dual-core MCUs (e.g. RP2040 where `SIO.SPINLOCK31` lives on single-cycle IOPORT rather than the AHB-Lite SRAM bus), `RttProtocol::acquire()` and `release()` pair hardware spinlock acquisition with `core::sync::atomic::fence(Ordering::SeqCst)` (`dmb sy`) and guard crash-ring writes with `try_borrow_mut()` so concurrent Core 0 + Core 1 `PERF` span frames never interleave or panic in `up_channels[0]`.
* **`:50000` RTT Bridge Yielding During GDB Stepping (`tools/host_debug/src/server.rs`)**: When `host_debug` serves both GDB (`:3333`/`:3334`) and `host_cli --gdb-bridge 127.0.0.1:50000`, each GDB single-step (`s`, `vCont;s`, `vCont;r`) stamps `gdb_priority_until_ms` (`250 ms` window). Background `:50000` RTT memory polls sleep `40 ms` while that window is active so SWD bandwidth is dedicated to sub-second source-line stepping.

```mermaid
sequenceDiagram
    participant HostPy as host.py (DaemonRunner)
    participant HostCli as host_cli (--json-events)
    participant SRAM as Target SRAM (_SEGGER_RTT)
    participant MCU as Target Firmware (Core 0/1)

    Note over HostCli,SRAM: 1. Pre-Reset Wipe & Descriptor Handshake
    HostCli->>SRAM: Halt Core 0, wipe 96 B at _SEGGER_RTT, reset & run
    MCU->>SRAM: cortex_m_rt::Reset copies .data ("SEGGER RTT" + channel ptrs)
    HostCli->>SRAM: Verify magic + ELF .data descriptors -> emit session_started

    Note over HostPy,MCU: 2 & 3. TargetBootState & ShellIdle Epoch Handshake
    MCU->>SRAM: set_rtt_boot_state(Booting) -> Board::init() -> set_rtt_boot_state(Ready)
    HostCli->>SRAM: Poll down_channels[0].flags -> BootStatusPoller
    HostCli->>HostPy: {"event": "boot_status", "state": "ready", "boot_ready": true}
    MCU->>SRAM: run_rtt_shell_loop! parks -> set_rtt_shell_idle(true) [epoch=1]
    HostCli->>SRAM: Verify cli_up & cli_down empty + IDLE flag -> ShellIdlePoller
    HostCli->>HostPy: {"event": "shell_idle", "epoch": 1} (boot_ready_event set)

    Note over HostPy,MCU: 4 & 5. Async CLI Dispatch, Echo Cancel & CommandCompleted
    HostPy->>HostCli: stdin "sensor status\n"
    HostCli->>SRAM: Write down_channels[0] (advance write ptr)
    MCU->>SRAM: Wake, set_rtt_shell_idle(false), execute_pending().await
    MCU->>SRAM: Write CLI lines to up_channels[1] + defmt "command execution succeeded" to up_channels[0]
    HostCli->>HostPy: Echo-cancelled {"event": "cli_output", ...} + {"event": "command_completed", "success": true}
    MCU->>SRAM: Re-park on RTT_SIGNAL -> set_rtt_shell_idle(true) [epoch=2]
    HostCli->>HostPy: Drain cli_up -> {"event": "shell_idle", "epoch": 2} (CLI call returns)
```
