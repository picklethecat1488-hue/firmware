//! Host UART wire transport configuration and trait scaffold (`UartWireTransport`).

use crate::transports::WireHostTransport;
use platform::types::WireTransportKind;
use tool_common::ProjectInfo;

/// Default high-speed UART wire baud rate (`1_000_000` bps, matching FTDI FT232RNQ on Carrier Board 2.0).
pub const DEFAULT_WIRE_UART_BAUD: u32 = 1_000_000;

/// Validated host configuration for opening a UART wire protocol session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UartTransportConfig {
    /// Serial port device path (e.g. `"/dev/cu.usbserial-0001"`).
    pub port: Option<String>,
    /// Baud rate in bits per second.
    pub baud: u32,
}

impl Default for UartTransportConfig {
    fn default() -> Self {
        Self {
            port: None,
            baud: DEFAULT_WIRE_UART_BAUD,
        }
    }
}

/// Scaffolded UART [`WireHostTransport`] validating stream metadata support before hardware bringup.
#[derive(Debug)]
pub struct UartWireTransport {
    config: UartTransportConfig,
}

impl UartWireTransport {
    /// Validate `ProjectInfo` stream support and serial port configuration for a UART wire session.
    pub fn open(
        project_info: Option<&ProjectInfo>,
        config: UartTransportConfig,
    ) -> Result<Self, String> {
        if let Some(info) = project_info {
            if !info.supports_transport(WireTransportKind::Uart) {
                return Err(format!(
                    "Target board '{}' (chip '{}') does not declare 'uart' in any .program_metadata_elf stream",
                    info.board_type, info.chip
                ));
            }
        }
        let Some(ref port_name) = config.port else {
            return Err(
                "UART transport requires --serial-port <PORT> (target UART DMA driver bringup pending)"
                    .to_string(),
            );
        };
        if config.baud == 0 {
            return Err("UART transport baud rate must be non-zero".to_string());
        }
        Err(format!(
            "UART wire transport scaffold validated for port '{}' @ {} baud, but target hardware UART link driver is not yet active",
            port_name, config.baud
        ))
    }

    /// Return the configured [`UartTransportConfig`].
    pub fn config(&self) -> &UartTransportConfig {
        &self.config
    }
}

impl WireHostTransport for UartWireTransport {
    fn kind(&self) -> WireTransportKind {
        WireTransportKind::Uart
    }

    fn poll_up(&mut self, _buf: &mut [u8]) -> Result<usize, String> {
        Err("UART wire transport is not connected".to_string())
    }

    fn write_down(&mut self, _framed_bytes: &[u8]) -> Result<usize, String> {
        Err("UART wire transport is not connected".to_string())
    }

    fn are_pipes_empty(&mut self) -> Result<(bool, bool), String> {
        Ok((true, true))
    }
}
