//! Stream-driven wire protocol (`_XER_WIRE`, UART, BLE), `defmt` decoding, and tracing abstractions for `host_cli`.

pub mod dump;
pub mod events;
pub mod session;
pub mod stream;
pub mod tracing;
pub mod transports;

pub use dump::dump_logs;
pub use events::{
    decode_defmt_println_to_cli_events, detect_shell_completion_event, extract_defmt_level,
    BootStatusPoller, CliChunkParser, HostCliEvent, ShellIdlePoller, TargetBootStatusReport,
};
pub use session::{
    run_wire_session, DemuxedWireItem, HostWireSession, StreamSelection, TransportSelection,
    WireAttachBehavior, WireEndpointConfig, WireOutputConfig, WireSessionOptions,
    WireTargetMetadata,
};
pub use stream::{cancel_echo, stream_logs};
pub use tool_common::autodetect_project_info;
pub use tracing::{
    export_trace_events_to_csv, export_trace_events_to_perfetto_json, format_target_namespace,
    LiveCoreSpanState, LiveSpanEntry, LiveTaskSpanStack, LiveTraceStreamProcessor,
};
pub use transports::{
    dump_xer_wire_memory, inspect_swd_boot_status, parse_rtt_channels, parse_xer_wire_block,
    run_boot_status, BleTransportConfig, BleWireTransport, BytePipeWireTransport,
    ParsedXerWireBlock, RttChannel, SwdWireChannelPair, TargetAccess, UartTransportConfig,
    UartWireTransport, WireHostTransport, DEFAULT_BLE_ATT_MTU, DEFAULT_WIRE_UART_BAUD,
};

/// Trait abstracting a defmt log source.
pub trait DefmtLogSource {
    /// Reads bytes from the log source into the provided buffer.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
}
