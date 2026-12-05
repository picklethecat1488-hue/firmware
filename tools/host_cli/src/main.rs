//! Host command-line utility for streaming `defmt` logs and running an interactive CLI shell over the firmware wire protocol (`swd`, `uart`, `ble`).

use clap::{Args, Parser, Subcommand};
use host_cli::{
    run_boot_status, run_wire_session, tracing, StreamSelection, TransportSelection,
    WireAttachBehavior, WireEndpointConfig, WireOutputConfig, WireSessionOptions,
    WireTargetMetadata, DEFAULT_WIRE_UART_BAUD,
};
use std::fs;
use std::path::PathBuf;

/// Default SWD probe clock frequency in kHz when `--speed` and `PROBE_RS_SPEED` are unset.
const DEFAULT_PROBE_SPEED_KHZ: u32 = 1_000;

/// Spinner tick interval in milliseconds when rendering interactive terminal status.
const SPINNER_TICK_MS: u64 = 80;

/// Available subcommands for `host_cli`.
#[derive(Subcommand, Debug, Clone)]
pub enum Commands {
    /// Query current target firmware boot status from `_XER_WIRE` / `_SEGGER_RTT` without resetting the MCU
    #[command(name = "boot-status")]
    BootStatus(BootStatusArgs),
}

/// Command-line arguments for `host_cli boot-status`.
#[derive(Args, Debug, Clone)]
pub struct BootStatusArgs {
    /// Path to the ELF binary containing `_XER_WIRE`, `_SEGGER_RTT`, and `.program_metadata`
    #[arg(short, long)]
    pub elf: PathBuf,

    /// Chip name (e.g., `"rp2040"` or `"MCXN947"`). Autodetected from ELF metadata if omitted.
    #[arg(short, long)]
    pub chip: Option<String>,

    /// Connect via a `host_debug` GDB RSP memory bridge (e.g. `"127.0.0.1:50000"`)
    #[arg(short = 'b', long)]
    pub gdb_bridge: Option<String>,

    /// Probe protocol speed in kHz
    #[arg(long)]
    pub speed: Option<u32>,

    /// Output single-line JSON instead of key-value text
    #[arg(long)]
    pub json: bool,
}

/// Top-level CLI options for `host_cli`.
#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "Streams defmt logs, interactive CLI console, and target boot status over the firmware wire protocol",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    /// Optional explicit subcommand (e.g. `boot-status`)
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Path to the ELF binary containing defmt table, stream metadata, and symbols
    #[arg(short, long)]
    pub elf: Option<PathBuf>,

    /// Chip name (e.g., `"rp2040"`). Autodetected from `.program_metadata_elf` if omitted.
    #[arg(short, long)]
    pub chip: Option<String>,

    /// Physical wire transport (`auto`, `swd`, `uart`, `ble`)
    #[arg(long, value_enum, default_value_t = TransportSelection::Auto)]
    pub transport: TransportSelection,

    /// Metadata-defined stream filter to subscribe to (`all`, `defmt`, `cli`)
    #[arg(long, value_enum, default_value_t = StreamSelection::All)]
    pub streams: StreamSelection,

    /// Serial port path when using `--transport uart` (e.g. `"/dev/cu.usbserial-0001"`)
    #[arg(long)]
    pub serial_port: Option<String>,

    /// Serial UART baud rate when using `--transport uart`
    #[arg(long, default_value_t = DEFAULT_WIRE_UART_BAUD)]
    pub baud: u32,

    /// BLE device name or peripheral UUID filter when using `--transport ble`
    #[arg(long)]
    pub ble_device: Option<String>,

    /// Optional runtime wire MTU to negotiate with target firmware upon attach (`64..=512`)
    #[arg(long)]
    pub mtu: Option<u16>,

    /// Dump currently buffered logs and exit immediately
    #[arg(short, long)]
    pub dump: bool,

    /// Query current target firmware boot status from `_XER_WIRE` / `_SEGGER_RTT` and exit
    #[arg(long)]
    pub boot_status: bool,

    /// Force raw bidirectional console mode, skipping all defmt decoding
    #[arg(short, long)]
    pub raw: bool,

    /// Read and dump raw `_XER_WIRE` and `_SEGGER_RTT` control blocks from target SRAM and exit
    #[arg(long)]
    pub dump_wire: bool,

    /// Reset the target CPU on start
    #[arg(long)]
    pub reset: bool,

    /// Connect via a `host_debug` GDB RSP memory bridge (e.g. `"127.0.0.1:50000"`)
    #[arg(short = 'b', long)]
    pub gdb_bridge: Option<String>,

    /// Emit structured single-line NDJSON events on stdout for `tools/host.py`
    #[arg(long, alias = "json")]
    pub json_events: bool,

    /// Show raw hex/ascii dump of initial cached CLI stream contents on start
    #[arg(long)]
    pub show_raw_cli: bool,

    /// Print the autodetected chip name from ELF metadata and exit
    #[arg(long)]
    pub print_chip: bool,

    /// Optional filename to output tracing events to in Perfetto/Chrome trace format
    #[arg(long, value_name = "FILE")]
    pub trace: Option<String>,

    /// Optional log file path receiving decoded defmt and CLI output instead of stdout/stderr
    #[arg(long, value_name = "LOG_FILE")]
    pub log_file: Option<PathBuf>,

    /// Trace collection duration in seconds. Required when `--trace` is specified.
    #[arg(long, value_name = "SECONDS")]
    pub duration: Option<u64>,

    /// Probe protocol speed in kHz
    #[arg(long)]
    pub speed: Option<u32>,
}

fn resolve_chip_name(
    explicit_chip: Option<&str>,
    project_info: Option<&tool_common::ProjectInfo>,
    elf_path: &std::path::Path,
    has_gdb_bridge: bool,
) -> Result<String, String> {
    if let Some(c) = explicit_chip {
        return Ok(c.to_string());
    }
    if let Some(info) = project_info {
        return Ok(info.chip.clone());
    }
    if has_gdb_bridge {
        return Ok("gdb_bridge".to_string());
    }
    Err(host_cli::autodetect_project_info(elf_path)
        .err()
        .unwrap_or_else(|| "Failed to infer chip from ELF".to_string()))
}

fn resolve_probe_speed(explicit_speed: Option<u32>) -> u32 {
    explicit_speed.unwrap_or_else(|| {
        std::env::var("PROBE_RS_SPEED")
            .ok()
            .and_then(|val| val.parse().ok())
            .unwrap_or(DEFAULT_PROBE_SPEED_KHZ)
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    if let Some(Commands::BootStatus(args)) = cli.command {
        let project_info = host_cli::autodetect_project_info(&args.elf).ok();
        let chip = resolve_chip_name(
            args.chip.as_deref(),
            project_info.as_ref(),
            &args.elf,
            args.gdb_bridge.is_some(),
        )?;
        let speed = resolve_probe_speed(args.speed);
        return run_boot_status(
            &chip,
            &args.elf,
            args.gdb_bridge.as_deref(),
            speed,
            args.json,
        );
    }

    let elf_path = cli
        .elf
        .as_ref()
        .ok_or("Argument error: --elf <ELF> is required")?;

    let project_info = host_cli::autodetect_project_info(elf_path).ok();

    if cli.boot_status {
        let chip = resolve_chip_name(
            cli.chip.as_deref(),
            project_info.as_ref(),
            elf_path,
            cli.gdb_bridge.is_some(),
        )?;
        let speed = resolve_probe_speed(cli.speed);
        return run_boot_status(
            &chip,
            elf_path,
            cli.gdb_bridge.as_deref(),
            speed,
            cli.json_events,
        );
    }

    if cli.trace.is_some() && cli.duration.is_none() {
        return Err("Argument error: --duration is required when --trace is specified".into());
    }

    let _chrome_guard = tracing::init_tracing(cli.trace.as_deref());

    if cli.print_chip {
        let info = match project_info {
            Some(info) => info,
            None => host_cli::autodetect_project_info(elf_path)?,
        };
        println!("{}", info.chip);
        return Ok(());
    }

    let spinner = if cli.json_events || cli.log_file.is_some() {
        indicatif::ProgressBar::hidden()
    } else {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_style(
            indicatif::ProgressStyle::default_spinner()
                .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏")
                .template("{spinner:.green} {msg}")
                .unwrap(),
        );
        pb.enable_steady_tick(std::time::Duration::from_millis(SPINNER_TICK_MS));
        pb
    };

    spinner.set_message("Reading project metadata and stream descriptors...");

    let chip = resolve_chip_name(
        cli.chip.as_deref(),
        project_info.as_ref(),
        elf_path,
        cli.gdb_bridge.is_some(),
    )?;

    spinner.set_message("Loading ELF and wire symbols...");
    let table = if cli.raw || cli.dump_wire {
        None
    } else {
        let elf_data = fs::read(elf_path)?;
        match defmt_decoder::Table::parse(&elf_data) {
            Ok(Some(parsed_table)) => Some(parsed_table),
            _ => None,
        }
    };

    let speed = resolve_probe_speed(cli.speed);

    run_wire_session(WireSessionOptions {
        target: WireTargetMetadata {
            chip: &chip,
            project_info: project_info.as_ref(),
            table: table.as_ref(),
            elf_path,
        },
        endpoint: WireEndpointConfig {
            transport: cli.transport,
            streams: cli.streams,
            gdb_bridge: cli.gdb_bridge.as_deref(),
            speed,
            serial_port: cli.serial_port.as_deref(),
            baud: cli.baud,
            ble_device: cli.ble_device.as_deref(),
            requested_mtu: cli.mtu,
        },
        behavior: WireAttachBehavior {
            reset: cli.reset,
            dump: cli.dump,
            dump_wire: cli.dump_wire,
            raw: cli.raw,
            duration: cli.duration,
        },
        output: WireOutputConfig {
            json_events: cli.json_events,
            show_raw_cli: cli.show_raw_cli,
            trace: cli.trace.is_some(),
            spinner: &spinner,
            log_file: cli.log_file.as_deref(),
        },
    })?;

    if cli.trace.is_some() {
        spinner.set_message("Flushing trace buffer to disk...");
    }
    drop(_chrome_guard);

    if let Some(ref trace_file) = cli.trace {
        spinner.set_message("Processing Perfetto trace timeline...");
        let raw_path = format!("{}.raw", trace_file);
        if let Err(e) = fs::copy(trace_file, &raw_path) {
            eprintln!(
                "Warning: failed to save raw trace copy to {}: {:?}",
                raw_path, e
            );
        }
        if let Err(e) = tracing::post_process_trace(trace_file, elf_path.to_str()) {
            eprintln!(
                "Warning: failed to post-process Perfetto trace file: {:?}",
                e
            );
        }
    }
    spinner.finish_and_clear();

    Ok(())
}
