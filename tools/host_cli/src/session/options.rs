//! Modular configuration structs for `host_cli` wire protocol sessions (`WireSessionOptions`).

use defmt_decoder::Table;
use platform::types::WireTransportKind;
use std::path::Path;
use tool_common::ProjectInfo;

/// User-selected stream filter (`--streams`).
#[derive(clap::ValueEnum, Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum StreamSelection {
    /// Stream all metadata-declared streams (`defmt` + `cli`).
    #[default]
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
#[derive(clap::ValueEnum, Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum TransportSelection {
    /// Automatically select `swd` when `--gdb-bridge` or SWD stream metadata is present.
    #[default]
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

/// Target ELF binary, `.program_metadata_elf` stream descriptors, and `defmt` symbol table.
#[derive(Clone, Copy)]
pub struct WireTargetMetadata<'a> {
    /// Target chip identifier (e.g. `"rp2040"`, `"MCXN947"`).
    pub chip: &'a str,
    /// Optional decoded `.program_metadata_elf` descriptor (`ProjectInfo::streams`).
    pub project_info: Option<&'a ProjectInfo>,
    /// Parsed `defmt` string table from `.elf` (`None` when `--raw` or `--dump-wire`).
    pub table: Option<&'a Table>,
    /// Path to the compiled target `.elf` binary.
    pub elf_path: &'a Path,
}

/// Physical wire transport, stream subscription filter, link parameters, and runtime MTU request.
#[derive(Clone, Copy)]
pub struct WireEndpointConfig<'a> {
    /// Selected physical transport (`auto`, `swd`, `uart`, `ble`).
    pub transport: TransportSelection,
    /// Stream subscription filter (`all`, `defmt`, `cli`).
    pub streams: StreamSelection,
    /// Optional `host_debug` `:50000` GDB RSP memory bridge endpoint (`--gdb-bridge`).
    pub gdb_bridge: Option<&'a str>,
    /// SWD probe clock frequency in kHz.
    pub speed: u32,
    /// Optional serial port path for `--transport uart`.
    pub serial_port: Option<&'a str>,
    /// Baud rate for `--transport uart`.
    pub baud: u32,
    /// Optional BLE peripheral filter for `--transport ble`.
    pub ble_device: Option<&'a str>,
    /// Optional runtime MTU to negotiate upon attach (`--mtu`).
    pub requested_mtu: Option<u16>,
}

impl<'a> WireEndpointConfig<'a> {
    /// Resolve the concrete [`WireTransportKind`] against `project_info`.
    pub fn resolve_transport(
        &self,
        project_info: Option<&ProjectInfo>,
    ) -> Result<WireTransportKind, String> {
        self.transport.resolve(
            project_info,
            self.gdb_bridge.is_some(),
            self.serial_port.is_some(),
            self.ble_device.is_some(),
        )
    }
}

/// Session lifecycle and one-shot diagnostic flags (`--reset`, `--dump`, `--dump-wire`, `--raw`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireAttachBehavior {
    /// Reset target CPU on initial attach (`--reset`).
    pub reset: bool,
    /// Drain currently buffered logs and exit immediately (`--dump`).
    pub dump: bool,
    /// Dump `_XER_WIRE` and `_SEGGER_RTT` control blocks from SRAM and exit (`--dump-wire`).
    pub dump_wire: bool,
    /// Raw bidirectional console passthrough mode (`--raw`).
    pub raw: bool,
    /// Optional bounded session duration in seconds (`--duration`).
    pub duration: Option<u64>,
}

/// Output formatting, terminal progress spinner, Perfetto span tracing, and `--log-file` sink.
#[derive(Clone, Copy)]
pub struct WireOutputConfig<'a> {
    /// Emit structured single-line NDJSON events on stdout (`--json-events`).
    pub json_events: bool,
    /// Show hex/ASCII dump of initial cached CLI bytes (`--show-raw-cli`).
    pub show_raw_cli: bool,
    /// Enable Chrome/Perfetto trace span logging (`--trace`).
    pub trace: bool,
    /// Terminal progress spinner.
    pub spinner: &'a indicatif::ProgressBar,
    /// Optional log file path receiving decoded output instead of terminal stdout.
    pub log_file: Option<&'a Path>,
}

/// Composite options governing [`crate::session::run_wire_session`].
#[derive(Clone, Copy)]
pub struct WireSessionOptions<'a> {
    /// Target ELF, chip, `.program_metadata_elf`, and `defmt` table metadata.
    pub target: WireTargetMetadata<'a>,
    /// Physical transport, stream filter, probe/UART/BLE parameters, and MTU request.
    pub endpoint: WireEndpointConfig<'a>,
    /// Attach lifecycle and diagnostic mode flags.
    pub behavior: WireAttachBehavior,
    /// Output formatting, spinner, tracing, and log-file configuration.
    pub output: WireOutputConfig<'a>,
}
