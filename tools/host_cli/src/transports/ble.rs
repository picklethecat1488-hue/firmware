//! Host BLE GATT wire transport configuration and trait scaffold (`BleWireTransport`).

use crate::transports::WireHostTransport;
use platform::types::WireTransportKind;
use tool_common::ProjectInfo;

/// Default initial BLE ATT notification payload MTU (`244` bytes with BLE 4.2/5.x Data Length Extension).
pub const DEFAULT_BLE_ATT_MTU: u16 = 244;

/// Validated host configuration for opening a BLE wire protocol session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleTransportConfig {
    /// Target BLE peripheral name or address filter (e.g. `"XERXES-CB2"`).
    pub device_id: Option<String>,
    /// Requested initial runtime payload MTU negotiated via `WireControlOp::NegotiateMtu`.
    pub initial_mtu: u16,
}

impl Default for BleTransportConfig {
    fn default() -> Self {
        Self {
            device_id: None,
            initial_mtu: DEFAULT_BLE_ATT_MTU,
        }
    }
}

/// Scaffolded BLE [`WireHostTransport`] validating stream metadata support before GATT NUS bringup.
#[derive(Debug)]
pub struct BleWireTransport {
    config: BleTransportConfig,
}

impl BleWireTransport {
    /// Validate `ProjectInfo` stream support and BLE target configuration.
    pub fn open(
        project_info: Option<&ProjectInfo>,
        config: BleTransportConfig,
    ) -> Result<Self, String> {
        if let Some(info) = project_info {
            if !info.supports_transport(WireTransportKind::Ble) {
                return Err(format!(
                    "Target board '{}' (chip '{}') does not declare 'ble' in any .program_metadata_elf stream",
                    info.board_type, info.chip
                ));
            }
        }
        let target_label = config.device_id.as_deref().unwrap_or("<auto-discover>");
        Err(format!(
            "BLE wire transport scaffold validated for device '{}' (initial MTU {} B), but GATT NUS radio adapter is not yet active",
            target_label, config.initial_mtu
        ))
    }

    /// Return the configured [`BleTransportConfig`].
    pub fn config(&self) -> &BleTransportConfig {
        &self.config
    }
}

impl WireHostTransport for BleWireTransport {
    fn kind(&self) -> WireTransportKind {
        WireTransportKind::Ble
    }

    fn poll_up(&mut self, _buf: &mut [u8]) -> Result<usize, String> {
        Err("BLE wire transport is not connected".to_string())
    }

    fn write_down(&mut self, _framed_bytes: &[u8]) -> Result<usize, String> {
        Err("BLE wire transport is not connected".to_string())
    }

    fn are_pipes_empty(&mut self) -> Result<(bool, bool), String> {
        Ok((true, true))
    }
}
