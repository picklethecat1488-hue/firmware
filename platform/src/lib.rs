//! Platform abstraction library exposing system, I/O, telemetry, and power services.

#![cfg_attr(all(target_arch = "arm", target_os = "none"), no_std)]
#![deny(missing_docs)]

extern crate self as platform;

/// CLI-related helpers and structures.
#[path = "services/cli.rs"]
pub mod cli;

#[doc(hidden)]
#[cfg(all(target_arch = "arm", target_os = "none"))]
pub use defmt;
#[doc(hidden)]
pub use embedded_cli;
#[doc(hidden)]
pub use embedded_io;

/// RP2040 panic handler module.
#[path = "system/panic.rs"]
pub mod panic_handler;

/// NOR Flash driver adapters.
#[path = "io/flash.rs"]
pub mod flash;

pub use flash::SharedFlashMutex;

/// SWD Real-Time Transfer (`_SEGGER_RTT`) ring buffers wrapped by [`wire`].
#[path = "system/rtt.rs"]
pub mod rtt;

/// Multiplexed multi-transport firmware wire protocol (`_XER_WIRE`, UART, BLE).
#[path = "wire/mod.rs"]
pub mod wire;

#[doc(hidden)]
#[path = "telemetry/logger.rs"]
pub mod defmt_logger;

/// Shared system state and power management utilities.
#[path = "system/scheduler.rs"]
pub mod system;

/// Battery manager module.
#[path = "power/battery.rs"]
pub mod battery_manager;

/// Power manager module.
#[path = "power/power.rs"]
pub mod power_manager;

/// Thermal manager module.
#[path = "power/thermal.rs"]
pub mod thermal_manager;

/// Periodic timer utility.
#[path = "io/timer.rs"]
pub mod periodic_timer;

/// Shared I2C blocking access wrapper structures.
#[path = "io/i2c.rs"]
pub mod i2c;

/// GPIO diagnostic and status utilities.
#[path = "io/gpio.rs"]
pub mod gpio;

/// Shared types and traits for the library.
#[path = "system/types.rs"]
pub mod types;

/// Core and execution liveness monitoring module.
#[path = "system/monitor.rs"]
pub mod core_monitor;

/// Gesture detection library.
pub use model::gesture as gesture_detector;

/// Async future demultiplexing helper utilities.
#[path = "system/select.rs"]
pub mod select;

/// System feature trait and tuples dispatcher.
#[path = "system/system_feature.rs"]
pub mod system_feature;

pub use battery_manager::BatteryManager;
pub use flash::BlockingAsyncFlash;
pub use gesture_detector::{GestureDetector, ProximityEvent, ProximityGestureDetector};
pub use periodic_timer::PeriodicTimer;
pub use power_manager::PowerManager;
pub use system::{transition_thermal_update, BatteryUpdateAction, TransitionError};
pub use thermal_manager::ThermalManager;
pub use types::{
    BatteryStatus, BootTrapMask, BootTrapReason, DeviceSupport, FsBufferGuard, GestureAction,
    InvalidBootTrapMask, MulticoreStack, ProximityAction, ThermalTransitionResult,
    ThermalUpdateAction,
};

/// Compile-time CBOR serialization helpers.
#[path = "telemetry/cbor.rs"]
pub mod cbor;

/// Shared directory index and key management utilities.
#[path = "services/directory.rs"]
pub mod directory;

pub use directory::MAX_FILE_NAME_LEN;

/// Consolidated conditional tracing module.
#[path = "telemetry/tracing.rs"]
pub mod tracing;

/// OnceLock synchronization primitive.
#[path = "system/once_lock.rs"]
pub mod once_lock;
pub use once_lock::{CliSignal, OnceLock};

/// Mock utility structures for testing.
#[cfg(any(test, not(all(target_arch = "arm", target_os = "none"))))]
pub mod mock;
