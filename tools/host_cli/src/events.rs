//! Structured NDJSON event protocol, RTT shell-idle flag poller, and CLI chunk parser for `host_cli --json-events`.

use serde_json::json;
use tool_common::{decode_rtt_boot_state, decode_rtt_shell_flags, TargetBootState};

/// ANSI erase-line control sequence emitted by `embedded-cli` when redrawing its input/prompt line.
pub const ANSI_CLEAR_LINE: &str = "\x1b[2K";

/// Structured single-line JSON event emitted by `host_cli --json-events` on stdout.
#[derive(Clone, Debug, PartialEq)]
pub enum HostCliEvent {
    /// Emitted once wire streams and transport have been resolved and bound on the target.
    SessionStarted {
        /// Target chip identifier (e.g. `"rp2040"` or `"MCXN947"`).
        chip: String,
        /// Active physical wire transport (`"swd"`, `"uart"`, or `"ble"`).
        transport: String,
        /// Whether the `defmt` log stream is active.
        defmt: bool,
        /// Whether the target-to-host `cli` stream is active.
        cli_up: bool,
        /// Whether the host-to-target `cli` stream is active.
        cli_down: bool,
    },
    /// Decoded target `defmt` log frame.
    Defmt {
        /// Log severity level (`"TRACE"`, `"DEBUG"`, `"INFO"`, `"WARN"`, `"ERROR"`).
        level: String,
        /// Optional formatted Rust module namespace (e.g. `"controller::shell_controller"`).
        module: Option<String>,
        /// Optional target Embassy timestamp in seconds.
        device_ts: Option<f64>,
        /// Plain decoded message text without ANSI escape sequences.
        message: String,
        /// Colorized / namespace-annotated display string for UI log streams.
        formatted: String,
    },
    /// Complete target CLI output line (excluding line-editor redraws).
    CliOutput {
        /// Cleaned single line of CLI output text.
        text: String,
    },
    /// Emitted when the target's RTT control flag (`RTT_SHELL_IDLE_FLAG`) indicates the shell is idle.
    ShellIdle {
        /// Wrapping 16-bit idle-transition epoch read from `_SEGGER_RTT.down_channels[0].flags`.
        epoch: u16,
    },
    /// Emitted when the target's RTT boot-state field (`TargetBootState`) changes across any firmware binary.
    BootStatus {
        /// Canonical boot state (`"reset"`, `"booting"`, `"ready"`, `"faulted"`).
        state: String,
        /// `true` once `TargetBootState::Ready` is asserted.
        boot_ready: bool,
        /// `true` when `RTT_SHELL_IDLE_FLAG` is also asserted.
        shell_idle: bool,
        /// Wrapping 16-bit idle-transition epoch read from `_SEGGER_RTT.down_channels[0].flags`.
        epoch: u16,
    },
    /// Emitted when `controller::shell_controller` logs synchronous or async command completion.
    CommandCompleted {
        /// True when the command succeeded, false when `command execution failed` was logged.
        success: bool,
        /// Optional failure reason parsed from `command execution failed: <reason>`.
        error: Option<String>,
        /// Optional target Embassy timestamp in seconds.
        device_ts: Option<f64>,
    },
    /// Structured live trace or telemetry event decoded from target RTT `defmt` frames.
    Trace {
        /// Monotonic target timestamp in microseconds (`embassy_time`).
        ts_us: u64,
        /// Logical timeline track name (`"CPU Core 0"`, `"Proximity (North)"`, etc.).
        track: String,
        /// Perfetto phase code (`"B"`, `"E"`, `"C"`, `"i"`).
        ph: String,
        /// Domain category (`"span"`, `"cpu_usage"`, `"sensor"`, `"telemetry"`).
        category: String,
        /// Span, counter, or sensor report name.
        name: String,
        /// Optional span identifier for pairing `B`/`E` slices into completed durations.
        span_id: Option<String>,
        /// Optional parent span identifier.
        parent_id: Option<String>,
        /// Optional Rust module path.
        module: Option<String>,
        /// Optional scalar value (for sensor distances, temperatures, CPU %, RPM, mV, mA).
        value: Option<f64>,
        /// Optional physical unit string (`"mm"`, `"mC"`, `"%"`, `"mV"`, `"mA"`, `"RPM"`).
        unit: Option<String>,
        /// Structured key-value arguments for inspector, CSV, Perfetto, and Rerun export.
        args: serde_json::Value,
    },
    /// Emitted when the active RTT session disconnects or terminates.
    SessionDisconnected {
        /// Optional error string if the session terminated due to a probe/read error.
        error: Option<String>,
    },
}

impl HostCliEvent {
    /// Serialize this event into a single-line JSON string (without trailing newline).
    pub fn to_json_line(&self) -> String {
        let value = match self {
            Self::SessionStarted {
                chip,
                transport,
                defmt,
                cli_up,
                cli_down,
            } => json!({
                "event": "session_started",
                "chip": chip,
                "transport": transport,
                "defmt": defmt,
                "cli_up": cli_up,
                "cli_down": cli_down,
            }),
            Self::Defmt {
                level,
                module,
                device_ts,
                message,
                formatted,
            } => json!({
                "event": "defmt",
                "level": level,
                "module": module,
                "device_ts": device_ts,
                "message": message,
                "formatted": formatted,
            }),
            Self::CliOutput { text } => json!({
                "event": "cli_output",
                "text": text,
            }),
            Self::ShellIdle { epoch } => json!({
                "event": "shell_idle",
                "epoch": epoch,
            }),
            Self::BootStatus {
                state,
                boot_ready,
                shell_idle,
                epoch,
            } => json!({
                "event": "boot_status",
                "state": state,
                "boot_ready": boot_ready,
                "shell_idle": shell_idle,
                "epoch": epoch,
            }),
            Self::CommandCompleted {
                success,
                error,
                device_ts,
            } => json!({
                "event": "command_completed",
                "success": success,
                "error": error,
                "device_ts": device_ts,
            }),
            Self::Trace {
                ts_us,
                track,
                ph,
                category,
                name,
                span_id,
                parent_id,
                module,
                value,
                unit,
                args,
            } => json!({
                "event": "trace_event",
                "ts_us": ts_us,
                "track": track,
                "ph": ph,
                "category": category,
                "name": name,
                "span_id": span_id,
                "parent_id": parent_id,
                "module": module,
                "value": value,
                "unit": unit,
                "args": args,
            }),
            Self::SessionDisconnected { error } => json!({
                "event": "session_disconnected",
                "error": error,
            }),
        };
        value.to_string()
    }
}

/// Extract the severity token (`TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`) from a `defmt` plain line.
pub fn extract_defmt_level(plain_line: &str) -> &'static str {
    for lvl in ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"] {
        if plain_line.split_whitespace().take(3).any(|tok| tok == lvl) {
            return lvl;
        }
    }
    "INFO"
}

/// Convert a decoded `defmt::println!` payload (`frame.level().is_none()`) into [`HostCliEvent::CliOutput`] events.
///
/// Splits multi-line payloads (such as welcome banners and table rows) on `\n`, strips `\r` and
/// ANSI erase-line redraw markers, and omits blank lines to match [`CliChunkParser`] semantics.
pub fn decode_defmt_println_to_cli_events(msg: &str) -> Vec<HostCliEvent> {
    let mut events = Vec::new();
    for raw_line in msg.split('\n') {
        let cleaned = raw_line.trim_matches('\r').replace(ANSI_CLEAR_LINE, "");
        if cleaned.trim().is_empty() {
            continue;
        }
        events.push(HostCliEvent::CliOutput { text: cleaned });
    }
    events
}

/// Inspect a decoded `defmt` frame for shell command completion markers.
pub fn detect_shell_completion_event(
    plain_line: &str,
    device_ts_sec: Option<f64>,
) -> Option<HostCliEvent> {
    if plain_line.contains("command execution succeeded") {
        return Some(HostCliEvent::CommandCompleted {
            success: true,
            error: None,
            device_ts: device_ts_sec,
        });
    }
    if let Some(idx) = plain_line.find("command execution failed") {
        let suffix = plain_line[idx + "command execution failed".len()..]
            .trim_start_matches(':')
            .trim();
        return Some(HostCliEvent::CommandCompleted {
            success: false,
            error: if suffix.is_empty() {
                None
            } else {
                Some(suffix.to_string())
            },
            device_ts: device_ts_sec,
        });
    }
    None
}

/// Stateful poller tracking `_SEGGER_RTT.down_channels[0].flags` idle transitions and epochs.
#[derive(Default, Debug, Clone)]
pub struct ShellIdlePoller {
    last_emitted_epoch: Option<u16>,
}

impl ShellIdlePoller {
    /// Construct a new [`ShellIdlePoller`].
    pub fn new() -> Self {
        Self {
            last_emitted_epoch: None,
        }
    }

    /// Evaluate the raw 32-bit `down_channels[0].flags` word alongside `cli_up_empty` and `cli_down_empty`.
    ///
    /// Emits `Some(epoch)` strictly once per idle epoch after both up and down CLI ring buffers are drained.
    pub fn poll(
        &mut self,
        down_flags: u32,
        cli_up_empty: bool,
        cli_down_empty: bool,
    ) -> Option<u16> {
        if !cli_up_empty || !cli_down_empty {
            return None;
        }
        let (is_idle, epoch) = decode_rtt_shell_flags(down_flags);
        if !is_idle {
            return None;
        }
        if self.last_emitted_epoch == Some(epoch) {
            return None;
        }
        self.last_emitted_epoch = Some(epoch);
        Some(epoch)
    }
}

/// Snapshot of target firmware boot status decoded from `_SEGGER_RTT.down_channels[0].flags`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetBootStatusReport {
    /// Target chip identifier (e.g. `"rp2040"` or `"MCXN947"`).
    pub chip: String,
    /// Decoded [`TargetBootState`] variant.
    pub state: TargetBootState,
    /// `true` once `state` is [`TargetBootState::Ready`].
    pub boot_ready: bool,
    /// `true` when `RTT_SHELL_IDLE_FLAG` is asserted.
    pub shell_idle: bool,
    /// Wrapping 16-bit shell idle epoch.
    pub epoch: u16,
}

impl TargetBootStatusReport {
    /// Construct a [`TargetBootStatusReport`] from a raw 32-bit `_SEGGER_RTT.down_channels[0].flags` word.
    pub fn from_rtt_flags(chip: &str, down_flags: u32) -> Self {
        let state = decode_rtt_boot_state(down_flags);
        let (shell_idle, epoch) = decode_rtt_shell_flags(down_flags);
        Self {
            chip: chip.to_string(),
            state,
            boot_ready: state.is_ready(),
            shell_idle,
            epoch,
        }
    }

    /// Construct an uninitialized [`TargetBootState::Reset`] report when `_SEGGER_RTT` has not yet been populated.
    pub fn reset_pending(chip: &str) -> Self {
        Self {
            chip: chip.to_string(),
            state: TargetBootState::Reset,
            boot_ready: false,
            shell_idle: false,
            epoch: 0,
        }
    }

    /// Serialize this report to single-line JSON for `host_cli boot-status --json` and `host.py`.
    pub fn to_json(&self) -> String {
        json!({
            "chip": self.chip,
            "state": self.state.as_str(),
            "boot_ready": self.boot_ready,
            "shell_idle": self.shell_idle,
            "epoch": self.epoch,
        })
        .to_string()
    }
}

/// Stateful poller tracking `_SEGGER_RTT.down_channels[0].flags` [`TargetBootState`] transitions across any binary.
#[derive(Default, Debug, Clone)]
pub struct BootStatusPoller {
    last_emitted_state: Option<TargetBootState>,
}

impl BootStatusPoller {
    /// Construct a new [`BootStatusPoller`].
    pub fn new() -> Self {
        Self {
            last_emitted_state: None,
        }
    }

    /// Evaluate `down_flags` and emit [`HostCliEvent::BootStatus`] whenever [`TargetBootState`] changes.
    pub fn poll(&mut self, down_flags: u32) -> Option<HostCliEvent> {
        let state = decode_rtt_boot_state(down_flags);
        if self.last_emitted_state == Some(state) {
            return None;
        }
        self.last_emitted_state = Some(state);
        let (shell_idle, epoch) = decode_rtt_shell_flags(down_flags);
        Some(HostCliEvent::BootStatus {
            state: state.as_str().to_string(),
            boot_ready: state.is_ready(),
            shell_idle,
            epoch,
        })
    }
}

/// Stateful line parser assembling arbitrary RTT CLI byte chunks into [`HostCliEvent::CliOutput`] lines.
#[derive(Default, Debug)]
pub struct CliChunkParser {
    pending: String,
    in_editor_redraw: bool,
}

impl CliChunkParser {
    /// Construct a new empty [`CliChunkParser`].
    pub fn new() -> Self {
        Self {
            pending: String::new(),
            in_editor_redraw: false,
        }
    }

    /// Push echo-cancelled RTT CLI bytes and return completed [`HostCliEvent::CliOutput`] events.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<HostCliEvent> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.pending.push_str(&String::from_utf8_lossy(bytes));
        let mut events = Vec::new();

        while let Some(nl_pos) = self.pending.find('\n') {
            let raw_line: String = self.pending.drain(..=nl_pos).collect();
            let had_clear = raw_line.contains(ANSI_CLEAR_LINE);
            let cleaned = raw_line
                .trim_end_matches(['\r', '\n'])
                .replace(ANSI_CLEAR_LINE, "");
            if self.in_editor_redraw {
                self.in_editor_redraw = false;
                continue;
            }
            if had_clear && cleaned.trim().is_empty() {
                // `embedded-cli` emits `\x1b[2K\r\n<prompt>` when drawing a multi-char prompt:
                // mark the unterminated tail immediately following `\x1b[2K\r\n` as editor redraw.
                self.in_editor_redraw = true;
                continue;
            }
            if cleaned.trim().is_empty() {
                continue;
            }
            events.push(HostCliEvent::CliOutput { text: cleaned });
        }

        if self.pending.contains(ANSI_CLEAR_LINE) {
            let stripped = self.pending.replace(ANSI_CLEAR_LINE, "").replace('\r', "");
            if stripped.is_empty() {
                self.pending.clear();
            } else {
                self.in_editor_redraw = true;
            }
        }

        events
    }

    /// Discard any unterminated prompt redraw sitting in `pending` when `ShellIdlePoller` observes idle,
    /// and return the structured [`HostCliEvent::ShellIdle`] event.
    pub fn on_shell_idle(&mut self, epoch: u16) -> HostCliEvent {
        self.pending.clear();
        self.in_editor_redraw = false;
        HostCliEvent::ShellIdle { epoch }
    }

    /// Flush any trailing non-empty output line on session teardown.
    pub fn flush_remaining(&mut self) -> Vec<HostCliEvent> {
        if self.pending.is_empty() || self.in_editor_redraw {
            self.pending.clear();
            self.in_editor_redraw = false;
            return Vec::new();
        }
        let cleaned = std::mem::take(&mut self.pending)
            .replace(ANSI_CLEAR_LINE, "")
            .trim_matches(['\r', '\n'])
            .to_string();
        if cleaned.trim().is_empty() {
            Vec::new()
        } else {
            vec![HostCliEvent::CliOutput { text: cleaned }]
        }
    }
}
