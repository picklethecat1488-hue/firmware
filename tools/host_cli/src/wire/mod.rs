//! Stream-driven `HostWireSession` multiplexer/demultiplexer and multi-transport session runner.

use crate::events::{
    decode_defmt_println_to_cli_events, detect_shell_completion_event, extract_defmt_level,
    BootStatusPoller, CliChunkParser, HostCliEvent, ShellIdlePoller,
};
use crate::stream::cancel_echo;
use crate::tracing::{format_target_namespace, handle_tracing_line, LiveTraceStreamProcessor};
use crate::transports::swd::{GdbTargetWrapper, ProbeRsCoreAccess};
use crate::transports::{
    dump_xer_wire_memory, parse_xer_wire_block, BleTransportConfig, BleWireTransport,
    SwdWireChannelPair, TargetAccess, UartTransportConfig, UartWireTransport, WireHostTransport,
    RTT_RESET_WIPE_BYTES, XER_WIRE_RESET_WIPE_BYTES,
};
use defmt_decoder::Table;
use platform::rtt::encode_rtt_status_flags;
use platform::types::{WireStreamDirection, WireTransportKind};
use platform::wire::{
    encode_control_frame_cobs, encode_wire_frame_cobs, DecoderStep, WireControlOp,
    WireFrameDecoder, DEFAULT_INITIAL_WIRE_MTU, MIN_WIRE_MTU, WIRE_FLAG_MORE, WIRE_STREAM_ID_CLI,
    WIRE_STREAM_ID_DEFMT, XER_WIRE_SYMBOL_NAME,
};
use probe_rs::probe::list::Lister;
use probe_rs::MemoryInterface as _;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;
use tool_common::{GdbClient, ProjectInfo};

/// Maximum unencoded frame buffer capacity in the host decoder (`4112` bytes, supporting up to 4 KiB OTA/bulk MTUs).
pub const MAX_HOST_RAW_FRAME_LEN: usize = 4112;

/// Maximum COBS-encoded frame buffer capacity in the host decoder (`4132` bytes).
pub const MAX_HOST_COBS_FRAME_LEN: usize = 4132;

/// User-selected stream filter (`--streams`).
#[derive(clap::ValueEnum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum StreamSelection {
    /// Stream all metadata-declared streams (`defmt` + `cli`).
    All,
    /// Stream only `defmt` structured logs.
    Defmt,
    /// Stream only interactive `cli` console I/O.
    Cli,
}

impl StreamSelection {
    /// Return `true` when `defmt` log decoding is enabled.
    pub const fn includes_defmt(self) -> bool {
        matches!(self, Self::All | Self::Defmt)
    }

    /// Return `true` when `cli` console I/O is enabled.
    pub const fn includes_cli(self) -> bool {
        matches!(self, Self::All | Self::Cli)
    }
}

/// User-selected wire transport (`--transport`).
#[derive(clap::ValueEnum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum TransportSelection {
    /// Automatically select `swd` when `--gdb-bridge` or SWD stream metadata is present.
    Auto,
    /// SWD memory-mapped wire protocol (`_XER_WIRE` wrapping `_SEGGER_RTT`).
    Swd,
    /// High-speed serial UART COBS+CRC16 wire protocol.
    Uart,
    /// Bluetooth Low Energy GATT COBS+CRC16 wire protocol.
    Ble,
}

impl TransportSelection {
    /// Resolve [`TransportSelection`] against optional `ProjectInfo` stream metadata and CLI flags.
    pub fn resolve(
        self,
        project_info: Option<&ProjectInfo>,
        has_gdb_bridge: bool,
        has_serial_port: bool,
        has_ble_device: bool,
    ) -> Result<WireTransportKind, String> {
        let chosen = match self {
            Self::Swd => WireTransportKind::Swd,
            Self::Uart => WireTransportKind::Uart,
            Self::Ble => WireTransportKind::Ble,
            Self::Auto => {
                if has_gdb_bridge {
                    WireTransportKind::Swd
                } else if has_serial_port {
                    WireTransportKind::Uart
                } else if has_ble_device {
                    WireTransportKind::Ble
                } else {
                    WireTransportKind::Swd
                }
            }
        };
        if let Some(info) = project_info {
            if !info.streams.is_empty() && !info.supports_transport(chosen) {
                return Err(format!(
                    "Target ELF '{}' (board '{}', chip '{}') does not declare transport '{}' in any .program_metadata_elf stream",
                    info.bin_name.as_deref().unwrap_or("<unknown>"),
                    info.board_type,
                    info.chip,
                    chosen.as_str()
                ));
            }
        }
        Ok(chosen)
    }
}

/// Output chunk produced by [`HostWireSession::ingest_up_bytes`].
#[derive(Clone, Debug, PartialEq)]
pub enum DemuxedWireItem {
    /// Complete reassembled `defmt` payload bytes from the metadata-declared `defmt` stream.
    DefmtBytes(Vec<u8>),
    /// Echo-cancelled UTF-8 `cli` output bytes from the metadata-declared `cli` stream.
    CliBytes(Vec<u8>),
    /// Structured [`HostCliEvent::BootStatus`] transition decoded from an in-band control frame.
    ControlBootEvent(HostCliEvent),
    /// Active negotiated MTU confirmed by [`WireControlOp::MtuAck`].
    MtuNegotiated(u16),
    /// Echoed sequence number from [`WireControlOp::PingAck`].
    PingAck(u16),
}

/// Metadata-driven host wire protocol multiplexer, fragment reassembler, and lifecycle tracker.
pub struct HostWireSession {
    defmt_stream_id: Option<u8>,
    cli_stream_id: Option<u8>,
    cli_supports_down: bool,
    negotiated_mtu: u16,
    decoder: WireFrameDecoder<MAX_HOST_COBS_FRAME_LEN, MAX_HOST_RAW_FRAME_LEN>,
    reassembly: HashMap<u8, Vec<u8>>,
    sent_echo_buffer: Vec<u8>,
    boot_poller: BootStatusPoller,
    idle_poller: ShellIdlePoller,
    latest_inband_flags: Option<u32>,
}

impl HostWireSession {
    /// Construct a [`HostWireSession`] bound to the stream table in `project_info` (or canonical
    /// fallback IDs `0 = defmt`, `1 = cli` when attaching to an ELF without stream descriptors)
    /// filtered by `selection` and `transport`.
    pub fn from_metadata(
        project_info: Option<&ProjectInfo>,
        transport: WireTransportKind,
        selection: StreamSelection,
    ) -> Self {
        let (defmt_id, cli_id, cli_down) = match project_info {
            Some(info) if !info.streams.is_empty() => {
                let d_id = info
                    .stream_by_name("defmt")
                    .filter(|s| selection.includes_defmt() && s.supports_transport(transport))
                    .map(|s| s.id);
                let cli_desc = info
                    .stream_by_name("cli")
                    .filter(|s| selection.includes_cli() && s.supports_transport(transport));
                let c_id = cli_desc.map(|s| s.id);
                let c_down = cli_desc
                    .map(|s| {
                        matches!(
                            s.direction,
                            WireStreamDirection::Down | WireStreamDirection::UpDown
                        )
                    })
                    .unwrap_or(false);
                (d_id, c_id, c_down)
            }
            _ => (
                selection.includes_defmt().then_some(WIRE_STREAM_ID_DEFMT),
                selection.includes_cli().then_some(WIRE_STREAM_ID_CLI),
                selection.includes_cli(),
            ),
        };

        Self {
            defmt_stream_id: defmt_id,
            cli_stream_id: cli_id,
            cli_supports_down: cli_down,
            negotiated_mtu: DEFAULT_INITIAL_WIRE_MTU,
            decoder: WireFrameDecoder::new(false),
            reassembly: HashMap::new(),
            sent_echo_buffer: Vec::new(),
            boot_poller: BootStatusPoller::new(),
            idle_poller: ShellIdlePoller::new(),
            latest_inband_flags: None,
        }
    }

    /// Reset framing and lifecycle pollers across a target reset or reconnect.
    pub fn reset_state(&mut self) {
        self.decoder.reset();
        self.reassembly.clear();
        self.sent_echo_buffer.clear();
        self.boot_poller = BootStatusPoller::new();
        self.idle_poller = ShellIdlePoller::new();
        self.latest_inband_flags = None;
    }

    /// Return `true` when the `defmt` stream is active in this session.
    pub const fn has_defmt(&self) -> bool {
        self.defmt_stream_id.is_some()
    }

    /// Return `true` when the `cli` up stream is active in this session.
    pub const fn has_cli_up(&self) -> bool {
        self.cli_stream_id.is_some()
    }

    /// Return `true` when the `cli` down stream is active in this session.
    pub const fn has_cli_down(&self) -> bool {
        self.cli_supports_down
    }

    /// Return the currently active maximum payload MTU in bytes.
    pub const fn negotiated_mtu(&self) -> u16 {
        self.negotiated_mtu
    }

    /// Return the count of corrupted COBS/CRC frames dropped by the host decoder.
    pub const fn dropped_corrupt_frames(&self) -> u32 {
        self.decoder.dropped_frames()
    }

    /// Ingest raw incoming bytes from [`WireHostTransport::poll_up`], returning demultiplexed items.
    pub fn ingest_up_bytes(&mut self, raw_bytes: &[u8]) -> Vec<DemuxedWireItem> {
        let mut out = Vec::new();
        for &b in raw_bytes {
            if let DecoderStep::FrameReady(hdr) = self.decoder.push_byte(b) {
                let payload = self.decoder.frame_payload();
                if hdr.is_control() {
                    if let Ok(op) = WireControlOp::decode(payload) {
                        match op {
                            WireControlOp::StatusSnapshot {
                                boot_state,
                                shell_idle,
                                epoch,
                            } => {
                                let synth_flags =
                                    encode_rtt_status_flags(1, boot_state, shell_idle, epoch);
                                self.latest_inband_flags = Some(synth_flags);
                                if let Some(ev) = self.boot_poller.poll(synth_flags) {
                                    out.push(DemuxedWireItem::ControlBootEvent(ev));
                                }
                            }
                            WireControlOp::MtuAck { max_payload_len } => {
                                self.negotiated_mtu = max_payload_len.max(MIN_WIRE_MTU);
                                out.push(DemuxedWireItem::MtuNegotiated(self.negotiated_mtu));
                            }
                            WireControlOp::PingAck { seq } => {
                                out.push(DemuxedWireItem::PingAck(seq));
                            }
                            WireControlOp::QueryStatus
                            | WireControlOp::NegotiateMtu { .. }
                            | WireControlOp::Ping { .. } => {}
                        }
                    }
                    continue;
                }

                let complete_payload = if hdr.has_more_fragments() {
                    let acc = self.reassembly.entry(hdr.stream_id).or_default();
                    acc.extend_from_slice(payload);
                    continue;
                } else if let Some(mut acc) = self.reassembly.remove(&hdr.stream_id) {
                    acc.extend_from_slice(payload);
                    acc
                } else {
                    payload.to_vec()
                };

                if Some(hdr.stream_id) == self.defmt_stream_id {
                    out.push(DemuxedWireItem::DefmtBytes(complete_payload));
                } else if Some(hdr.stream_id) == self.cli_stream_id {
                    let cleaned = cancel_echo(&complete_payload, &mut self.sent_echo_buffer);
                    if !cleaned.is_empty() {
                        out.push(DemuxedWireItem::CliBytes(cleaned));
                    }
                }
            }
        }
        out
    }

    /// Evaluate passive or in-band status flags once transport pipes report `(up_empty, down_empty)`,
    /// returning `(optional_boot_event, optional_idle_epoch)`.
    pub fn poll_lifecycle_flags(
        &mut self,
        passive_flags: Option<u32>,
        up_empty: bool,
        down_empty: bool,
    ) -> (Option<HostCliEvent>, Option<u16>) {
        let effective_flags = passive_flags.or(self.latest_inband_flags);
        let Some(flags) = effective_flags else {
            return (None, None);
        };
        let boot_ev = self.boot_poller.poll(flags);
        let has_incomplete_fragments = !self.reassembly.is_empty();
        let idle_epoch = if self.has_cli_up() && self.has_cli_down() {
            self.idle_poller
                .poll(flags, up_empty && !has_incomplete_fragments, down_empty)
        } else {
            None
        };
        (boot_ev, idle_epoch)
    }

    /// Encode outbound user CLI input into one or more `0x00`-prefixed COBS+CRC16 frames (`leading_sync_zero = true`)
    /// and record expected echo bytes for [`cancel_echo`].
    pub fn encode_cli_input(&mut self, input_bytes: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let Some(stream_id) = self.cli_stream_id else {
            return Ok(Vec::new());
        };
        if !self.cli_supports_down || input_bytes.is_empty() {
            return Ok(Vec::new());
        }

        for &b in input_bytes {
            if b == b'\n' || b == b'\r' {
                self.sent_echo_buffer.push(b'\r');
                self.sent_echo_buffer.push(b'\n');
            } else {
                self.sent_echo_buffer.push(b);
            }
        }
        if self.sent_echo_buffer.len() > 1024 {
            self.sent_echo_buffer.clear();
        }

        let chunk_cap = (self.negotiated_mtu as usize).max(MIN_WIRE_MTU as usize);
        let mut frames = Vec::new();
        let mut offset = 0usize;
        while offset < input_bytes.len() {
            let end = (offset + chunk_cap).min(input_bytes.len());
            let flags = if end < input_bytes.len() {
                WIRE_FLAG_MORE
            } else {
                0
            };
            let mut buf = vec![0u8; (end - offset) + 16];
            let n =
                encode_wire_frame_cobs(stream_id, flags, &input_bytes[offset..end], true, &mut buf)
                    .map_err(|e| format!("Failed to encode CLI wire frame: {:?}", e))?;
            buf.truncate(n);
            frames.push(buf);
            offset = end;
        }
        Ok(frames)
    }

    /// Encode a `0x00`-prefixed [`WireControlOp`] packet (`QueryStatus`, `NegotiateMtu`, `Ping`) for the down pipe.
    pub fn encode_control_request(&self, op: &WireControlOp) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; 32];
        let n = encode_control_frame_cobs(op, true, &mut buf)
            .map_err(|e| format!("Failed to encode wire control request: {:?}", e))?;
        buf.truncate(n);
        Ok(buf)
    }
}

/// Options governing [`run_wire_session`].
pub struct WireSessionOptions<'a> {
    /// Target chip identifier (e.g. `"rp2040"`, `"MCXN947"`).
    pub chip: &'a str,
    /// Optional decoded `.program_metadata_elf` descriptor (`ProjectInfo::streams`).
    pub project_info: Option<&'a ProjectInfo>,
    /// Parsed `defmt` table from `.elf`.
    pub table: Option<&'a Table>,
    /// Path to target `.elf` binary.
    pub elf_path: &'a Path,
    /// Drain currently buffered logs and exit immediately.
    pub dump: bool,
    /// Raw bidirectional console passthrough mode (`--raw`).
    pub raw: bool,
    /// Dump `_XER_WIRE` and `_SEGGER_RTT` control blocks from SRAM and exit (`--dump-wire`).
    pub dump_wire: bool,
    /// Reset target CPU on initial attach (`--reset`).
    pub reset: bool,
    /// Optional `host_debug` `:50000` RSP memory bridge endpoint (`--gdb-bridge`).
    pub gdb_bridge: Option<&'a str>,
    /// Emit structured single-line NDJSON events on stdout (`--json-events`).
    pub json_events: bool,
    /// Show hex/ASCII dump of initial cached CLI bytes (`--show-raw-cli`).
    pub show_raw_cli: bool,
    /// Terminal progress spinner.
    pub spinner: &'a indicatif::ProgressBar,
    /// Stream filter (`all`, `defmt`, `cli`).
    pub streams: StreamSelection,
    /// Selected wire transport (`auto`, `swd`, `uart`, `ble`).
    pub transport: TransportSelection,
    /// Optional serial port path for `--transport uart`.
    pub serial_port: Option<&'a str>,
    /// Baud rate for `--transport uart`.
    pub baud: u32,
    /// Optional BLE peripheral filter for `--transport ble`.
    pub ble_device: Option<&'a str>,
    /// Optional runtime MTU to negotiate upon attach (`--mtu`).
    pub requested_mtu: Option<u16>,
    /// Enable Chrome/Perfetto trace span logging.
    pub trace: bool,
    /// Optional session duration in seconds (`--duration`).
    pub duration: Option<u64>,
    /// SWD probe clock frequency in kHz.
    pub speed: u32,
    /// Optional log file path receiving decoded output instead of terminal stdout.
    pub log_file: Option<&'a Path>,
}

/// Run an interactive or JSON-event wire protocol session against the target device.
pub fn run_wire_session(opts: WireSessionOptions<'_>) -> Result<(), Box<dyn std::error::Error>> {
    let resolved_transport = opts.transport.resolve(
        opts.project_info,
        opts.gdb_bridge.is_some(),
        opts.serial_port.is_some(),
        opts.ble_device.is_some(),
    )?;

    match resolved_transport {
        WireTransportKind::Uart => {
            let _ = UartWireTransport::open(
                opts.project_info,
                UartTransportConfig {
                    port: opts.serial_port.map(str::to_string),
                    baud: opts.baud,
                },
            )?;
            return Ok(());
        }
        WireTransportKind::Ble => {
            let _ = BleWireTransport::open(
                opts.project_info,
                BleTransportConfig {
                    device_id: opts.ble_device.map(str::to_string),
                    initial_mtu: opts.requested_mtu.unwrap_or(DEFAULT_INITIAL_WIRE_MTU),
                },
            )?;
            return Ok(());
        }
        WireTransportKind::Swd => {}
    }

    let mut running = true;
    let shutdown_requested = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let shutdown_flag = std::sync::Arc::clone(&shutdown_requested);
        let _ = ctrlc::set_handler(move || {
            shutdown_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }

    let start_time = std::time::Instant::now();
    let mut log_file_writer: Option<io::BufWriter<std::fs::File>> =
        if let Some(path) = opts.log_file {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            Some(io::BufWriter::new(file))
        } else {
            None
        };

    let xer_wire_addr = tool_common::find_symbol_address(opts.elf_path, XER_WIRE_SYMBOL_NAME)
        .ok()
        .flatten();
    let rtt_symbol_addr = match tool_common::find_symbol_address(opts.elf_path, "_SEGGER_RTT") {
        Ok(Some(addr)) => {
            opts.spinner.set_message(format!(
                "Found SWD wire/RTT control block at 0x{:08X}",
                xer_wire_addr.unwrap_or(addr)
            ));
            addr
        }
        _ => return Err("Could not locate symbol address of _SEGGER_RTT in ELF".into()),
    };

    let elf_data = std::fs::read(opts.elf_path)?;
    let object_file = object::File::parse(&*elf_data).ok();
    let addr2line_ctx = object_file
        .as_ref()
        .and_then(|obj| addr2line::Context::new(obj).ok());

    let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let stdin_eof = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stream_cli = opts.streams.includes_cli();
    if stream_cli && !opts.dump {
        use std::io::Read;
        let eof_flag = std::sync::Arc::clone(&stdin_eof);
        std::thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 128];
            loop {
                match stdin.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        if stdin_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    _ => {
                        eof_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        break;
                    }
                }
            }
        });
    }

    let mut is_reconnecting = false;
    let mut wire_session =
        HostWireSession::from_metadata(opts.project_info, WireTransportKind::Swd, opts.streams);
    let mut live_trace_processor = LiveTraceStreamProcessor::new();
    let mut pending_down_frames = VecDeque::<Vec<u8>>::new();

    loop {
        if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) || !running {
            break;
        }

        let mut gdb_client_store = None;
        let mut probe_rs_session_store = None;

        opts.spinner.reset();
        opts.spinner.enable_steady_tick(Duration::from_millis(80));

        let connection_res = if let Some(host) = opts.gdb_bridge {
            let addr = tool_common::normalize_rtt_bridge_addr(host);
            opts.spinner
                .set_message(format!("Connecting to GDB bridge session at {}...", addr));
            match GdbClient::connect(&addr) {
                Ok(client) => {
                    gdb_client_store = Some(client);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        } else {
            opts.spinner.set_message(format!(
                "Connecting to SWD probe for chip '{}'...",
                opts.chip
            ));
            let lister = Lister::new();
            let probes = lister.list_all();
            match probes
                .first()
                .ok_or_else(|| "No debug probes connected".to_string())
                .and_then(|info| info.open().map_err(|e| format!("{:?}", e)))
            {
                Ok(mut probe) => {
                    let _ = probe.set_speed(opts.speed);
                    match probe.attach(opts.chip, probe_rs::Permissions::default()) {
                        Ok(mut session) => {
                            let core_setup = (|| -> Result<(), String> {
                                let mut core = session.core(0).map_err(|e| format!("{:?}", e))?;
                                if opts.reset && !is_reconnecting {
                                    opts.spinner.set_message("Resetting target CPU...");
                                    let _ = core.halt(Duration::from_millis(50));
                                    if let Some(w_addr) = xer_wire_addr {
                                        let _ =
                                            core.write_8(w_addr, &[0u8; XER_WIRE_RESET_WIPE_BYTES]);
                                    }
                                    let _ =
                                        core.write_8(rtt_symbol_addr, &[0u8; RTT_RESET_WIPE_BYTES]);
                                    let _ = core.flush();
                                    core.reset().map_err(|e| {
                                        format!("Failed to reset target CPU: {:?}", e)
                                    })?;
                                    wire_session.reset_state();
                                    std::thread::sleep(Duration::from_millis(50));
                                    let _ = core.run();
                                    std::thread::sleep(Duration::from_millis(50));
                                    if core.core_halted().unwrap_or(false) {
                                        let _ = core.reset();
                                        let _ = core.run();
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                } else {
                                    let status = core.status().map_err(|e| format!("{:?}", e))?;
                                    if status.is_halted() {
                                        let _ = core.run();
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                }
                                is_reconnecting = true;
                                Ok(())
                            })();
                            match core_setup {
                                Ok(()) => {
                                    probe_rs_session_store = Some(session);
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(format!("{:?}", e)),
                    }
                }
                Err(e) => Err(e),
            }
        };

        if let Err(err) = connection_res {
            if opts.dump || opts.dump_wire {
                return Err(format!("Connection failed: {}", err).into());
            }
            opts.spinner
                .set_message(format!("Connection failed: {}. Retrying in 350ms...", err));
            std::thread::sleep(Duration::from_millis(350));
            continue;
        }

        let target_box: Box<dyn TargetAccess + '_> = if let Some(ref mut client) = gdb_client_store
        {
            Box::new(GdbTargetWrapper { client })
        } else if let Some(ref mut session) = probe_rs_session_store {
            let core = match session.core(0) {
                Ok(c) => c,
                Err(e) => {
                    opts.spinner.set_message(format!(
                        "Failed to access Core 0: {:?}. Retrying in 1s...",
                        e
                    ));
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };
            Box::new(ProbeRsCoreAccess::new(core))
        } else {
            unreachable!();
        };

        struct BoxedTargetAccess<'t>(Box<dyn TargetAccess + 't>);
        impl TargetAccess for BoxedTargetAccess<'_> {
            fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
                self.0.read_mem(addr, buf)
            }
            fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String> {
                self.0.write_mem(addr, buf)
            }
        }
        let mut boxed_access = BoxedTargetAccess(target_box);

        if opts.dump_wire {
            opts.spinner.finish_and_clear();
            dump_xer_wire_memory(&mut boxed_access, xer_wire_addr, rtt_symbol_addr)?;
            return Ok(());
        }

        let Some(wire_sym_addr) = xer_wire_addr else {
            return Err(format!(
                "ELF '{}' does not contain symbol '{}'",
                opts.elf_path.display(),
                XER_WIRE_SYMBOL_NAME
            )
            .into());
        };

        opts.spinner
            .set_message("Verifying _XER_WIRE control block...");
        let parsed_block =
            match parse_xer_wire_block(&mut boxed_access, wire_sym_addr, object_file.as_ref()) {
                Ok(block) => block,
                Err(e) => {
                    if stream_cli
                        && !opts.dump
                        && stdin_eof.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        break;
                    }
                    opts.spinner.set_message(format!(
                        "Waiting for _XER_WIRE init ({}). Retrying in 100ms...",
                        e
                    ));
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };

        let mut transport = SwdWireChannelPair::new(boxed_access, parsed_block);
        if let Err(e) = transport.enable_blocking_up_mode() {
            if opts.dump {
                return Err(format!("Failed to set SWD wire blocking mode: {}", e).into());
            }
            opts.spinner.set_message(format!(
                "Failed to set SWD wire flags: {}. Retrying in 250ms...",
                e
            ));
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }

        if let Some(req_mtu) = opts.requested_mtu {
            if let Ok(mtu_pkt) = wire_session.encode_control_request(&WireControlOp::NegotiateMtu {
                max_payload_len: req_mtu,
            }) {
                pending_down_frames.push_back(mtu_pkt);
            }
        }

        opts.spinner.finish_and_clear();

        // Parse defmt DWARF locations BEFORE emitting `SessionStarted`.
        let mut defmt_decoder = opts.table.map(|t| t.new_stream_decoder());
        let locations = opts.table.and_then(|t| t.get_locations(&elf_data).ok());

        let emit_json = |ev: &HostCliEvent| {
            println!("{}", ev.to_json_line());
            let _ = io::stdout().flush();
        };

        if opts.json_events && !opts.dump {
            emit_json(&HostCliEvent::SessionStarted {
                chip: opts.chip.to_string(),
                transport: WireTransportKind::Swd.as_str().to_string(),
                defmt: wire_session.has_defmt(),
                cli_up: wire_session.has_cli_up(),
                cli_down: wire_session.has_cli_down(),
            });
        } else if !opts.dump && log_file_writer.is_none() {
            println!(
                "Wire session connected over '{}' (MTU {} B). Active streams:",
                WireTransportKind::Swd.as_str(),
                wire_session.negotiated_mtu()
            );
            if wire_session.has_defmt() {
                println!(
                    "  - Stream {}: \"defmt\" (encoding=defmt, up)",
                    WIRE_STREAM_ID_DEFMT
                );
            }
            if wire_session.has_cli_up() {
                println!(
                    "  - Stream {}: \"cli\" (encoding=utf8, up_down)",
                    WIRE_STREAM_ID_CLI
                );
            }
            println!("\nSession Started (Press Ctrl+C to exit):\n");
        }

        let mut cli_chunk_parser = CliChunkParser::new();
        let mut raw_buf = [0u8; 2048];
        let mut stdout_at_bol = true;
        let mut run_error: Option<String> = None;
        let mut shown_raw_cli_once = false;

        if opts.dump {
            println!("Draining buffered wire streams:\n");
            loop {
                let n = transport.poll_up(&mut raw_buf)?;
                if n == 0 {
                    break;
                }
                for item in wire_session.ingest_up_bytes(&raw_buf[..n]) {
                    if let DemuxedWireItem::DefmtBytes(bytes) = item {
                        if let Some(ref mut dec) = defmt_decoder {
                            dec.received(&bytes);
                            while let Ok(frame) = dec.decode() {
                                println!("{}", frame.display(false));
                            }
                        }
                    } else if let DemuxedWireItem::CliBytes(bytes) = item {
                        let _ = io::stdout().write_all(&bytes);
                    }
                }
            }
            let _ = io::stdout().flush();
            return Ok(());
        }

        loop {
            let mut did_work = false;
            let mut pending_completions = Vec::<HostCliEvent>::new();

            // 1. Drain multiplexed wire up-pipe completely before evaluating `ShellIdle`!
            loop {
                match transport.poll_up(&mut raw_buf) {
                    Ok(n) if n > 0 => {
                        did_work = true;
                        if opts.raw {
                            let _ = io::stdout().write_all(&raw_buf[..n]);
                            let _ = io::stdout().flush();
                            continue;
                        }

                        for item in wire_session.ingest_up_bytes(&raw_buf[..n]) {
                            match item {
                                DemuxedWireItem::ControlBootEvent(boot_ev) => {
                                    if opts.json_events {
                                        emit_json(&boot_ev);
                                    }
                                }
                                DemuxedWireItem::MtuNegotiated(_) | DemuxedWireItem::PingAck(_) => {
                                }
                                DemuxedWireItem::DefmtBytes(defmt_bytes) => {
                                    if let Some(ref mut dec) = defmt_decoder {
                                        dec.received(&defmt_bytes);
                                        process_decoded_defmt_frames(
                                            dec.as_mut(),
                                            &locations,
                                            &addr2line_ctx,
                                            opts.table,
                                            opts.json_events,
                                            opts.trace,
                                            &mut log_file_writer,
                                            &mut live_trace_processor,
                                            &mut pending_completions,
                                            &mut stdout_at_bol,
                                            &emit_json,
                                        );
                                    }
                                }
                                DemuxedWireItem::CliBytes(cli_bytes) => {
                                    if opts.show_raw_cli && !shown_raw_cli_once && !opts.json_events
                                    {
                                        shown_raw_cli_once = true;
                                        println!(
                                            "\n--- Raw CLI Stream Dump ({} bytes) ---",
                                            cli_bytes.len()
                                        );
                                        crate::transports::swd::print_hex_ascii_dump(0, &cli_bytes);
                                        println!("--- End of Dump ---\n");
                                    }
                                    if let Some(ref mut lw) = log_file_writer {
                                        let _ = lw.write_all(&cli_bytes);
                                        let _ = lw.flush();
                                    }
                                    if opts.json_events {
                                        for ev in cli_chunk_parser.push_bytes(&cli_bytes) {
                                            emit_json(&ev);
                                        }
                                    } else if log_file_writer.is_none() {
                                        if let Some(&last) = cli_bytes.last() {
                                            stdout_at_bol = last == b'\n';
                                        }
                                        let _ = io::stdout().write_all(&cli_bytes);
                                        let _ = io::stdout().flush();
                                    }
                                }
                            }
                        }
                    }
                    Ok(_) => break,
                    Err(e) => {
                        run_error = Some(format!("Wire up-pipe read error: {}", e));
                        break;
                    }
                }
            }

            if run_error.is_some() {
                break;
            }
            for comp_ev in pending_completions.drain(..) {
                emit_json(&comp_ev);
            }

            // 2. Encode stdin input into framed CLI packets and flush pending down-pipe frames
            loop {
                match stdin_rx.try_recv() {
                    Ok(input_bytes) => {
                        if opts.raw {
                            pending_down_frames.push_back(input_bytes);
                        } else if let Ok(frames) = wire_session.encode_cli_input(&input_bytes) {
                            for f in frames {
                                pending_down_frames.push_back(f);
                            }
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if stream_cli {
                            running = false;
                        }
                        break;
                    }
                }
            }

            while let Some(front) = pending_down_frames.pop_front() {
                did_work = true;
                match transport.write_down(&front) {
                    Ok(n) if n == front.len() => {}
                    Ok(n) => {
                        pending_down_frames.push_front(front[n..].to_vec());
                        break;
                    }
                    Err(e) => {
                        pending_down_frames.push_front(front);
                        run_error = Some(format!("Wire down-pipe write error: {}", e));
                        break;
                    }
                }
            }

            if run_error.is_some() {
                break;
            }

            // 3. Poll lifecycle & `ShellIdle` once both up and down pipes are empty
            if opts.json_events {
                if let Ok((up_empty, down_empty)) = transport.are_pipes_empty() {
                    let passive_flags = transport.read_passive_status_flags().ok().flatten();
                    let (boot_ev_opt, idle_epoch_opt) = wire_session.poll_lifecycle_flags(
                        passive_flags,
                        up_empty,
                        down_empty && pending_down_frames.is_empty(),
                    );
                    if let Some(boot_ev) = boot_ev_opt {
                        emit_json(&boot_ev);
                    }
                    if let Some(epoch) = idle_epoch_opt {
                        emit_json(&cli_chunk_parser.on_shell_idle(epoch));
                    }
                }
            }

            if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
                running = false;
            }
            if let Some(secs) = opts.duration {
                if start_time.elapsed().as_secs() >= secs {
                    running = false;
                }
            }
            if !running {
                break;
            }
            if !did_work {
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        drop(transport);
        drop(probe_rs_session_store);
        drop(gdb_client_store);

        if opts.json_events {
            for ev in cli_chunk_parser.flush_remaining() {
                emit_json(&ev);
            }
            emit_json(&HostCliEvent::SessionDisconnected {
                error: run_error.clone(),
            });
        }

        if let Some(err) = run_error {
            if !running || shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            eprintln!("\nConnection lost: {}. Reconnecting...", err);
            for _ in 0..10 {
                if !running || shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        } else {
            break;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_decoded_defmt_frames<R, F>(
    dec: &mut dyn defmt_decoder::StreamDecoder,
    locations: &Option<std::collections::BTreeMap<u64, defmt_decoder::Location>>,
    addr2line_ctx: &Option<addr2line::Context<R>>,
    table: Option<&Table>,
    json_events: bool,
    trace: bool,
    log_file_writer: &mut Option<io::BufWriter<std::fs::File>>,
    live_trace_processor: &mut LiveTraceStreamProcessor,
    pending_completions: &mut Vec<HostCliEvent>,
    stdout_at_bol: &mut bool,
    emit_json: &F,
) where
    R: addr2line::gimli::Reader<Offset = usize>,
    F: Fn(&HostCliEvent),
{
    loop {
        match dec.decode() {
            Ok(frame) => {
                let plain_line = frame.display(false).to_string();
                let line_str_raw = frame.display(true).to_string();

                let module_path = locations
                    .as_ref()
                    .and_then(|locs| locs.get(&frame.index()))
                    .map(|loc| loc.module.as_str());
                let clean_module = module_path.map(format_target_namespace);

                let device_ts_sec = frame
                    .display_timestamp()
                    .map(|ts| ts.to_string())
                    .and_then(|s| s.trim().parse::<f64>().ok());
                let device_ts = device_ts_sec.map(|ts_sec| ts_sec * 1_000_000.0);
                let raw_msg = frame.display_message().to_string();

                if frame.level().is_none() {
                    if let Some(ref mut lw) = log_file_writer {
                        let _ = writeln!(lw, "{}", raw_msg);
                        let _ = lw.flush();
                    }
                    if json_events {
                        for cli_ev in decode_defmt_println_to_cli_events(&raw_msg) {
                            emit_json(&cli_ev);
                        }
                    } else if log_file_writer.is_none() {
                        if !*stdout_at_bol {
                            println!();
                        }
                        println!("{}", raw_msg);
                        *stdout_at_bol = true;
                    }
                    continue;
                }

                if json_events {
                    for trace_ev in live_trace_processor.process_defmt_frame(
                        &plain_line,
                        &raw_msg,
                        clean_module.as_deref(),
                        device_ts,
                    ) {
                        emit_json(&trace_ev);
                    }
                }

                match handle_tracing_line(&line_str_raw, clean_module.as_deref(), device_ts) {
                    Ok(true) => continue,
                    Err(e) => {
                        eprintln!("Error parsing trace line: {}", e);
                        continue;
                    }
                    Ok(false) => {}
                }
                match handle_intercepted_crash_dump(&plain_line, addr2line_ctx, table) {
                    Ok(true) => continue,
                    Err(e) => {
                        eprintln!("Error parsing crash dump: {}", e);
                        continue;
                    }
                    Ok(false) => {}
                }

                if trace {
                    let (file, line, ns) = if let Some(loc) =
                        locations.as_ref().and_then(|locs| locs.get(&frame.index()))
                    {
                        (
                            loc.file.display().to_string(),
                            loc.line as i64,
                            format_target_namespace(&loc.module),
                        )
                    } else {
                        (String::new(), 0i64, "target".to_string())
                    };
                    tracing::info!(
                        target: "device_log",
                        code_filepath = file,
                        code_lineno = line,
                        code_namespace = ns,
                        device_ts = device_ts.unwrap_or(0.0),
                        "{}",
                        raw_msg
                    );
                }

                let mut line_str = line_str_raw;
                if let Some(ref ns) = clean_module {
                    if !ns.is_empty() {
                        let module_context = format!("\x1b[36m[{}]\x1b[0m ", ns);
                        let mut inserted = false;
                        for lvl in &["TRACE", "DEBUG", "INFO", "WARN", "ERROR"] {
                            if let Some(pos) = line_str.find(lvl) {
                                let rest = &line_str[pos..];
                                if let Some(space_pos) = rest.find(' ') {
                                    line_str.insert_str(pos + space_pos + 1, &module_context);
                                    inserted = true;
                                    break;
                                }
                            }
                        }
                        if !inserted {
                            line_str = format!("{}{}", module_context, line_str);
                        }
                    }
                }

                if let Some(ref mut lw) = log_file_writer {
                    if !line_str.contains("Device Telemetry: ") {
                        let _ = writeln!(lw, "[DEFMT] {}", plain_line);
                        let _ = lw.flush();
                    }
                }
                if json_events {
                    if !line_str.contains("Device Telemetry: ") {
                        emit_json(&HostCliEvent::Defmt {
                            level: extract_defmt_level(&plain_line).to_string(),
                            module: clean_module.clone(),
                            device_ts: device_ts_sec,
                            message: plain_line.clone(),
                            formatted: line_str.clone(),
                        });
                    }
                    if let Some(comp_ev) = detect_shell_completion_event(&plain_line, device_ts_sec)
                    {
                        pending_completions.push(comp_ev);
                    }
                } else if log_file_writer.is_none() && !line_str.contains("Device Telemetry: ") {
                    if !*stdout_at_bol {
                        println!();
                    }
                    println!("{}", line_str);
                    *stdout_at_bol = true;
                }
            }
            Err(defmt_decoder::DecodeError::UnexpectedEof) => break,
            Err(defmt_decoder::DecodeError::Malformed) => break,
        }
    }
}

fn split_cbor_display(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut bracket_level = 0;

    let s = s.trim();
    let s = if s.starts_with('[') && s.ends_with(']') {
        &s[1..s.len() - 1]
    } else {
        s
    };

    for c in s.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                current.push(c);
            }
            '[' => {
                if !in_quotes {
                    bracket_level += 1;
                }
                current.push(c);
            }
            ']' => {
                if !in_quotes {
                    bracket_level -= 1;
                }
                current.push(c);
            }
            ',' if !in_quotes && bracket_level == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current.trim().to_string());
    }
    parts
}

fn parse_u32(s: &str) -> u32 {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or(0)
    } else {
        s.parse::<u32>().unwrap_or(0)
    }
}

fn decode_hex(s: &str) -> Vec<u8> {
    let s = s.trim().trim_start_matches("h'").trim_end_matches('\'');
    let mut bytes = Vec::new();
    let mut chars = s.chars().filter(|c| c.is_ascii_hexdigit());
    while let (Some(c1), Some(c2)) = (chars.next(), chars.next()) {
        let hex_str: String = [c1, c2].iter().collect();
        if let Ok(b) = u8::from_str_radix(&hex_str, 16) {
            bytes.push(b);
        }
    }
    bytes
}

fn handle_intercepted_crash_dump<R>(
    log_line: &str,
    context: &Option<addr2line::Context<R>>,
    defmt_table: Option<&defmt_decoder::Table>,
) -> Result<bool, &'static str>
where
    R: addr2line::gimli::Reader<Offset = usize>,
{
    const MAX_CORES: usize = 2;

    let Some(idx) = log_line.find("Crash Dump: ") else {
        return Ok(false);
    };
    let array_str = &log_line[idx + "Crash Dump: ".len()..];
    let parts = split_cbor_display(array_str);
    if parts.len() < 4 {
        return Err("Malformed crash dump: CBOR array has fewer than 4 elements");
    }

    let revision_hash = parts[0].trim_matches('"').to_string();
    let system_logs = decode_hex(&parts[1]);
    let uuid_bytes = decode_hex(&parts[2]);
    let mut uuid = [0u8; 16];
    if uuid_bytes.len() == 16 {
        uuid.copy_from_slice(&uuid_bytes);
    }

    let core_parts = split_cbor_display(&parts[3]);
    if core_parts.is_empty() {
        return Err("Malformed crash dump: no cores in CBOR cores array");
    }

    let parse_core = |core_str: &str| -> Result<platform::types::CoreDump, &'static str> {
        let fields = split_cbor_display(core_str);
        if fields.len() < 10 {
            return Err("Malformed core dump: fewer than 10 elements in CoreDump array");
        }
        let bt_str = fields[7].trim_matches(|c| c == '[' || c == ']');
        let backtrace: Vec<u32> = if bt_str.trim().is_empty() {
            Vec::new()
        } else {
            bt_str.split(',').map(parse_u32).collect()
        };
        let mut bt = [0u32; 32];
        for (i, &val) in backtrace.iter().enumerate().take(32) {
            bt[i] = val;
        }
        Ok(platform::types::CoreDump {
            r0: parse_u32(&fields[0]),
            r1: parse_u32(&fields[1]),
            r2: parse_u32(&fields[2]),
            r3: parse_u32(&fields[3]),
            sp: parse_u32(&fields[4]),
            lr: parse_u32(&fields[5]),
            pc: parse_u32(&fields[6]),
            backtrace: bt,
            backtrace_len: parse_u32(&fields[8]),
            panicked: fields[9].trim().parse::<bool>().unwrap_or(false),
        })
    };

    let mut cores = [platform::types::CoreDump::new(); MAX_CORES];
    for (i, part) in core_parts.iter().enumerate().take(MAX_CORES) {
        cores[i] = parse_core(part)?;
    }

    let dump = platform::types::CrashDump {
        revision_hash: &revision_hash,
        system_logs: &system_logs,
        uuid,
        cores,
    };

    tool_common::print_crash_dump(
        "🔥 TARGET DEVICE CRASH DETECTED 🔥",
        &dump,
        context,
        defmt_table,
    );
    Ok(true)
}
