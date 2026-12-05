use minicbor::{Decode, Encode};
use model::types::SystemLedState;

/// Stack scan limit in words (8 KB stack coverage)
pub const STACK_SCAN_LIMIT: u32 = 2048;

/// Capacity of the global circular crash log buffer in bytes.
pub const CRASH_LOG_BUFFER_SIZE: usize = 1024;

/// Global circular log buffer for crash logging.
pub struct LogBuffer {
    /// Internal byte buffer.
    pub buffer: [u8; CRASH_LOG_BUFFER_SIZE],
    /// Current write head.
    pub head: usize,
    /// Index of the oldest valid frame start.
    pub tail: usize,
    /// Whether the buffer has wrapped around.
    pub wrapped: bool,
}

impl LogBuffer {
    /// Creates a new empty LogBuffer.
    pub const fn new() -> Self {
        Self {
            buffer: [0u8; CRASH_LOG_BUFFER_SIZE],
            head: 0,
            tail: 0,
            wrapped: false,
        }
    }

    /// Writes a complete frame of bytes to the circular log buffer.
    /// Each frame is stored with a 2-byte length prefix to allow tracking frame boundaries.
    pub fn write_frame(&mut self, frame: &[u8]) {
        let frame_len = frame.len();
        if frame_len > 1000 {
            // Frame is too large to fit in the buffer, ignore it
            return;
        }
        let total_bytes = 2 + frame_len;

        if self.wrapped || self.head + total_bytes > CRASH_LOG_BUFFER_SIZE {
            self.wrapped = true;
        }

        // If tail is inside the range of bytes we are about to overwrite, advance it
        while self.wrapped && self.circular_distance(self.head, self.tail) < total_bytes {
            // Read length prefix at tail
            let l_high = self.buffer[self.tail];
            let l_low = self.buffer[(self.tail + 1) % CRASH_LOG_BUFFER_SIZE];
            let len = ((l_high as usize) << 8) | (l_low as usize);
            // Advance tail past this frame
            self.tail = (self.tail + 2 + len) % CRASH_LOG_BUFFER_SIZE;
        }

        // Write 2-byte length prefix
        self.buffer[self.head] = (frame_len >> 8) as u8;
        self.buffer[(self.head + 1) % CRASH_LOG_BUFFER_SIZE] = (frame_len & 0xFF) as u8;
        self.head = (self.head + 2) % CRASH_LOG_BUFFER_SIZE;

        // Write frame data
        for &b in frame {
            self.buffer[self.head] = b;
            self.head = (self.head + 1) % CRASH_LOG_BUFFER_SIZE;
        }
    }

    fn circular_distance(&self, from: usize, to: usize) -> usize {
        if to >= from {
            to - from
        } else {
            CRASH_LOG_BUFFER_SIZE - from + to
        }
    }
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl core::fmt::Write for LogBuffer {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.write_frame(s.as_bytes());
        Ok(())
    }
}

/// A target-agnostic trait representing a blocking flash storage driver.
#[allow(clippy::result_unit_err)]
pub trait PanicFlash: Send {
    /// Read data from the flash storage.
    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), ()>;
    /// Write data to the flash storage.
    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), ()>;
    /// Erase a range of flash memory.
    fn erase(&mut self, from: u32, to: u32) -> Result<(), ()>;
    /// Capacity of the flash partition.
    fn capacity(&self) -> usize;
}

impl<F> PanicFlash for F
where
    F: embedded_storage::nor_flash::NorFlash + embedded_storage::nor_flash::ReadNorFlash + Send,
{
    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), ()> {
        embedded_storage::nor_flash::ReadNorFlash::read(self, offset, bytes).map_err(|_| ())
    }
    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), ()> {
        embedded_storage::nor_flash::NorFlash::write(self, offset, bytes).map_err(|_| ())
    }
    fn erase(&mut self, from: u32, to: u32) -> Result<(), ()> {
        embedded_storage::nor_flash::NorFlash::erase(self, from, to).map_err(|_| ())
    }
    fn capacity(&self) -> usize {
        embedded_storage::nor_flash::ReadNorFlash::capacity(self)
    }
}

/// Structure representing the captured panic state of any core.
pub struct CorePanicState {
    /// Flag indicating that a core has panicked.
    pub panicked: core::sync::atomic::AtomicBool,
    /// Saved R0 register.
    pub r0: u32,
    /// Saved R1 register.
    pub r1: u32,
    /// Saved R2 register.
    pub r2: u32,
    /// Saved R3 register.
    pub r3: u32,
    /// Saved SP register.
    pub sp: u32,
    /// Saved LR register.
    pub lr: u32,
    /// Saved PC register.
    pub pc: u32,
    /// Saved stack top.
    pub stack_top: u32,
    /// Saved panic message characters (UTF-8).
    pub message: [u8; 64],
    /// Length of the saved panic message.
    pub message_len: u8,
}

#[cfg(all(
    target_arch = "arm",
    target_os = "none",
    not(feature = "deferred-strings")
))]
struct BufferWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

#[cfg(all(
    target_arch = "arm",
    target_os = "none",
    not(feature = "deferred-strings")
))]
impl<'a> core::fmt::Write for BufferWriter<'a> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let len = bytes.len().min(self.buf.len() - self.pos);
        self.buf[self.pos..self.pos + len].copy_from_slice(&bytes[..len]);
        self.pos += len;
        Ok(())
    }
}

impl CorePanicState {
    /// Create a new empty panic state.
    pub fn new_empty() -> Self {
        Self {
            panicked: core::sync::atomic::AtomicBool::new(false),
            r0: 0,
            r1: 0,
            r2: 0,
            r3: 0,
            sp: 0,
            lr: 0,
            pc: 0,
            stack_top: 0,
            message: [0u8; 64],
            message_len: 0,
        }
    }

    /// Capture a snapshot of registers via volatile writes.
    ///
    /// # Safety
    /// This method is unsafe because it performs raw volatile writes to the fields of this struct,
    /// which may reside in shared memory accessed across CPU cores.
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    #[allow(clippy::needless_range_loop)]
    pub unsafe fn capture_snapshot(&mut self, stack_top: u32, message: &[u8; 64], message_len: u8) {
        let r0: u32;
        let r1: u32;
        let r2: u32;
        let r3: u32;
        let sp: u32;
        let lr: u32;
        let pc: u32;
        core::arch::asm!("mov {}, r0", out(reg) r0);
        core::arch::asm!("mov {}, r1", out(reg) r1);
        core::arch::asm!("mov {}, r2", out(reg) r2);
        core::arch::asm!("mov {}, r3", out(reg) r3);
        core::arch::asm!("mov {}, sp", out(reg) sp);
        core::arch::asm!("mov {}, lr", out(reg) lr);
        core::arch::asm!("mov {}, pc", out(reg) pc);

        let self_ptr = self as *mut Self;
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).r0), r0);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).r1), r1);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).r2), r2);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).r3), r3);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).sp), sp);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).lr), lr);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).pc), pc);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).stack_top), stack_top);
        for i in 0..64 {
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*self_ptr).message[i]), message[i]);
        }
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*self_ptr).message_len),
            message_len,
        );
    }

    /// Capture a snapshot of registers via volatile writes (host mock).
    ///
    /// # Safety
    /// This is a mock function on host and is always safe to call.
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    pub unsafe fn capture_snapshot(
        &mut self,
        _stack_top: u32,
        _message: &[u8; 64],
        _message_len: u8,
    ) {
    }

    /// Read the register state using volatile reads.
    ///
    /// # Safety
    /// This method is unsafe because it reads from raw pointers pointing to the fields of this struct,
    /// which may be concurrently written to by other CPU cores.
    #[allow(clippy::needless_range_loop)]
    pub unsafe fn volatile_clone(&self) -> Self {
        let self_ptr = self as *const Self;
        let mut msg_buf = [0u8; 64];
        for i in 0..64 {
            msg_buf[i] = core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).message[i]));
        }
        let message_len = core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).message_len));

        Self {
            panicked: core::sync::atomic::AtomicBool::new(
                self.panicked.load(core::sync::atomic::Ordering::Acquire),
            ),
            r0: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).r0)),
            r1: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).r1)),
            r2: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).r2)),
            r3: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).r3)),
            sp: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).sp)),
            lr: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).lr)),
            pc: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).pc)),
            stack_top: core::ptr::read_volatile(core::ptr::addr_of!((*self_ptr).stack_top)),
            message: msg_buf,
            message_len,
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl CorePanicState {
    /// Create a new panic state by capturing the current registers.
    pub fn new(info: &core::panic::PanicInfo) -> Self {
        let mut r0: u32;
        let mut r1: u32;
        let mut r2: u32;
        let mut r3: u32;
        let sp: u32;
        let lr: u32;

        unsafe {
            core::arch::asm!(
                "mov {0}, r0",
                "mov {1}, r1",
                "mov {2}, r2",
                "mov {3}, r3",
                out(reg) r0,
                out(reg) r1,
                out(reg) r2,
                out(reg) r3,
            );
            core::arch::asm!("mov {}, sp", out(reg) sp);
            core::arch::asm!("mov {}, lr", out(reg) lr);
        }

        let mut msg_buf = [0u8; 64];
        #[cfg(not(feature = "deferred-strings"))]
        let message_len = {
            let mut writer = BufferWriter {
                buf: &mut msg_buf,
                pos: 0,
            };
            let _ = core::fmt::write(&mut writer, format_args!("{}", info.message()));
            writer.pos as u8
        };
        #[cfg(feature = "deferred-strings")]
        let message_len = {
            let _ = info;
            let _ = &mut msg_buf;
            0u8
        };

        Self {
            panicked: core::sync::atomic::AtomicBool::new(false),
            r0,
            r1,
            r2,
            r3,
            sp,
            lr,
            pc: 0,
            stack_top: 0,
            message: msg_buf,
            message_len,
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
/// Configuration parameters for the panic handler
pub struct PanicConfig {
    /// Flash driver reference
    pub flash: &'static mut dyn PanicFlash,
    /// Offset range in flash partition used for filesystem
    pub range: MapFilesystem,
    /// Static filesystem buffer used as workspace during panic writes
    pub fs_buf: &'static mut [u8],
    /// Maximum number of rolling crash logs (modulo limit)
    pub max_crash_logs: u32,
}

/// Result of a battery update state transition.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct BatteryTransitionResult {
    /// The new battery critical flag value.
    pub new_battery_critical: bool,
    /// The next system status if a transition occurred.
    pub next_status: Option<model::types::SystemStatus>,
}

/// Context info containing state-of-charge measurements.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct BatteryUpdateInfo {
    /// Percentage integer (0-100)
    pub state_of_charge: u8,
    /// Is the charger connected?
    pub charging: bool,
    /// Is there a fault?
    pub is_fault: bool,
}

/// Threshold values for battery safety transitions.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct BatteryThresholds {
    /// Critical SOC percentage limit
    pub critical_threshold: u8,
    /// Recovery hysteresis value
    pub hysteresis: u8,
}

/// Structure representing a serialized crash dump in CBOR.
/// Structure representing a serialized core dump in CBOR.
#[derive(Clone, Copy, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct CoreDump {
    /// Register R0
    #[n(0)]
    pub r0: u32,
    /// Register R1
    #[n(1)]
    pub r1: u32,
    /// Register R2
    #[n(2)]
    pub r2: u32,
    /// Register R3
    #[n(3)]
    pub r3: u32,
    /// Register SP
    #[n(4)]
    pub sp: u32,
    /// Register LR
    #[n(5)]
    pub lr: u32,
    /// Register PC
    #[n(6)]
    pub pc: u32,
    /// Backtrace program counters
    #[n(7)]
    pub backtrace: [u32; 32],
    /// Number of valid entries in the backtrace array
    #[n(8)]
    pub backtrace_len: u32,
    /// Whether this core panicked
    #[n(9)]
    pub panicked: bool,
}

impl Default for CoreDump {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreDump {
    /// Create a new, empty CoreDump.
    pub const fn new() -> Self {
        Self {
            r0: 0,
            r1: 0,
            r2: 0,
            r3: 0,
            sp: 0,
            lr: 0,
            pc: 0,
            backtrace: [0u32; 32],
            backtrace_len: 0,
            panicked: false,
        }
    }
}

/// Structure representing a serialized crash dump in CBOR.
#[derive(Clone, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct CrashDump<'a> {
    /// Git revision hash of the firmware
    #[n(0)]
    pub revision_hash: &'a str,
    /// Circular log buffer raw bytes
    #[cbor(with = "minicbor::bytes")]
    #[n(1)]
    pub system_logs: &'a [u8],
    /// Unique identifier (UUID) for this crash dump
    #[cbor(with = "minicbor::bytes")]
    #[n(2)]
    pub uuid: [u8; 16],
    /// Core dumps for all cores
    #[n(3)]
    pub cores: [CoreDump; 2],
}

/// Individual partition layout metadata.
#[derive(Clone, Copy, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct PartitionMetadata {
    /// Type/kind of partition (0 = Calibration, 1 = Telemetry)
    #[n(0)]
    pub kind: u32,
    /// The virtual memory flash address of the partition
    #[n(1)]
    pub address: u32,
    /// The size of the partition in bytes
    #[n(2)]
    pub size: u32,
}

/// Compile-time firmware tracing mode embedded in `.program_metadata`.
#[derive(Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cbor(index_only)]
#[repr(u8)]
pub enum FirmwareTraceMode {
    /// Standard build with no trace instrumentation (`NONE`).
    #[n(0)]
    None = 0,
    /// Sensor reports & measured values only (`SENSOR`).
    #[n(1)]
    Sensor = 1,
    /// Execution spans, CPU usage %, and non-sensor telemetry (`PERF`).
    #[n(2)]
    Perf = 2,
    /// Audio subsystem stream & DSP frame tracing (`AUDIO`).
    #[n(3)]
    Audio = 3,
}

impl FirmwareTraceMode {
    /// Resolve the active compile-time firmware trace mode from Cargo features.
    pub const fn active() -> Self {
        if cfg!(feature = "trace-perf") {
            Self::Perf
        } else if cfg!(feature = "trace-sensors") {
            Self::Sensor
        } else if cfg!(feature = "trace-audio") {
            Self::Audio
        } else {
            Self::None
        }
    }

    /// Return the canonical lowercase mode identifier (`"none"`, `"sensor"`, `"perf"`, `"audio"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sensor => "sensor",
            Self::Perf => "perf",
            Self::Audio => "audio",
        }
    }
}

/// Maximum byte capacity for the compact on-flash `.program_metadata` CBOR header (`<= 12` bytes).
pub const COMPACT_PROGRAM_METADATA_CAP: usize = 16;

/// Compact on-device `.program_metadata` header (`<= 12` bytes including its 2-byte CRC-16 prefix).
///
/// Variable-length strings (`chip`, `board_type`, `bin_name`) and flash partition tables live in
/// the unallocated `.program_metadata_elf` `(INFO)` section of the `.elf` file and are deferred-loaded
/// on the host via `elf_meta_crc16` / `board_crc16`.
#[derive(Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct ProgramMetadataCompact {
    /// 16-bit CRC-16-CCITT digest of the deferred `.program_metadata_elf` CBOR payload.
    #[n(0)]
    pub elf_meta_crc16: u16,
    /// 16-bit CRC-16-CCITT digest of the canonical `board_type` identifier string.
    #[n(1)]
    pub board_crc16: u16,
    /// Whether the firmware was compiled in release profile (`true` = release, `false` = debug).
    #[n(2)]
    pub release_build: bool,
    /// Active compile-time tracing mode (`None`, `Sensor`, `Perf`, `Audio`).
    #[n(3)]
    pub trace_mode: FirmwareTraceMode,
}

impl ProgramMetadataCompact {
    /// Statically serialize the compact `<= 12`-byte `.program_metadata` header prefixed by its 16-bit CRC-16-CCITT.
    pub const fn serialize(
        elf_meta_crc16: u16,
        board_crc16: u16,
        release_build: bool,
        trace_mode: FirmwareTraceMode,
    ) -> crate::cbor::ConstCborWriter<COMPACT_PROGRAM_METADATA_CAP> {
        crate::cbor::ConstCborWriter::<COMPACT_PROGRAM_METADATA_CAP>::new()
            .write_array_header(4)
            .write_u32(elf_meta_crc16 as u32)
            .write_u32(board_crc16 as u32)
            .write_bool(release_build)
            .write_u32(trace_mode as u32)
            .prepend_crc16()
    }
}

/// Supported physical wire transport kinds for a multiplexed firmware stream.
#[derive(Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cbor(index_only)]
pub enum WireTransportKind {
    /// SWD memory-mapped ring pipe (`_XER_WIRE` wrapping `_SEGGER_RTT`).
    #[n(0)]
    Swd = 0,
    /// High-speed UART serial byte link.
    #[n(1)]
    Uart = 1,
    /// Bluetooth Low Energy GATT byte stream.
    #[n(2)]
    Ble = 2,
}

impl WireTransportKind {
    /// Canonical lowercase identifier (`"swd"`, `"uart"`, `"ble"`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Swd => "swd",
            Self::Uart => "uart",
            Self::Ble => "ble",
        }
    }

    /// Parse a transport identifier string (`"swd"`, `"uart"`, `"ble"`, case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("swd") {
            Some(Self::Swd)
        } else if name.eq_ignore_ascii_case("uart") {
            Some(Self::Uart)
        } else if name.eq_ignore_ascii_case("ble") {
            Some(Self::Ble)
        } else {
            None
        }
    }
}

/// Allowed traffic direction for a declared firmware wire stream.
#[derive(Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cbor(index_only)]
pub enum WireStreamDirection {
    /// Target-to-host stream only (`"up"`).
    #[n(0)]
    Up = 0,
    /// Host-to-target stream only (`"down"`).
    #[n(1)]
    Down = 1,
    /// Bidirectional target and host stream (`"up_down"`).
    #[n(2)]
    UpDown = 2,
}

impl WireStreamDirection {
    /// Canonical lowercase identifier (`"up"`, `"down"`, `"up_down"`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::UpDown => "up_down",
        }
    }
}

/// Payload string encoding for a declared firmware wire stream.
#[derive(Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cbor(index_only)]
pub enum WireStreamEncoding {
    /// Deferred `.defmt` structured log and `cli_writeln!` frame encoding (`"defmt"`).
    #[n(0)]
    Defmt = 0,
    /// UTF-8 console / interactive shell string encoding (`"utf8"`).
    #[n(1)]
    Utf8 = 1,
}

impl WireStreamEncoding {
    /// Canonical lowercase identifier (`"defmt"`, `"utf8"`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Defmt => "defmt",
            Self::Utf8 => "utf8",
        }
    }
}

/// Compile-time stream descriptor emitted into `.program_metadata_elf` (`0 (INFO)`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct StreamMetadata<'a> {
    /// Logical stream identifier (`0` = `defmt`, `1` = `cli`, etc.).
    pub id: u8,
    /// Human-readable stream name (`"defmt"`, `"cli"`).
    pub name: &'a str,
    /// Stream-specific wire protocol version (`1`).
    pub protocol_version: u8,
    /// Stream direction (`Up`, `Down`, `UpDown`).
    pub direction: WireStreamDirection,
    /// Stream string encoding (`Defmt`, `Utf8`).
    pub encoding: WireStreamEncoding,
    /// Supported physical transports for this stream (`Swd`, `Uart`, `Ble`).
    pub transports: &'a [WireTransportKind],
    /// Optional target-to-host pipe size budget in bytes.
    pub up_size: Option<u32>,
    /// Optional host-to-target pipe size budget in bytes.
    pub down_size: Option<u32>,
}

/// Deferred project strings, partition table, and stream descriptors stored only inside the host
/// `.elf` file (`.program_metadata_elf` `0 (INFO)` section — zero target flash footprint).
#[derive(Clone)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct ProjectMetadata<'a> {
    /// Chip name (e.g. "rp2040", "MCXN947").
    pub chip: &'a str,
    /// Flash write alignment/size in bytes.
    pub flash_write_size: u32,
    /// Flash erase sector size in bytes.
    pub flash_erase_size: u32,
    /// Stack scan limit in words.
    pub stack_scan_limit: u32,
    /// Flash base address (e.g. `0x1000_0000`).
    pub flash_start: u32,
    /// Array of partition metadata (`0 = fs`, `1 = telemetry`, `2 = metadata`).
    pub partitions: [PartitionMetadata; 3],
    /// Canonical board type identifier (e.g. `"rp2040_flash_2mb"`, `"carrier_board"`).
    pub board_type: &'a str,
    /// Compiled Cargo binary target name (e.g. `"cat_detector_shell"`, `"cat_detector_app"`).
    pub bin_name: Option<&'a str>,
    /// Declared multiplexed wire streams for this board.
    pub streams: &'a [StreamMetadata<'a>],
}

impl<'a> ProjectMetadata<'a> {
    /// Compute the exact serialized byte length (including 2-byte CRC-16-CCITT prefix) of the
    /// `.program_metadata_elf` CBOR table at compile time without any hardcoded buffer capacity.
    #[allow(clippy::too_many_arguments)]
    pub const fn measure_elf_table(
        chip: &'a str,
        board_type: &'a str,
        bin_name: &'a str,
        flash_write_size: u32,
        flash_erase_size: u32,
        stack_scan_limit: u32,
        flash_start: u32,
        fs_address: u32,
        fs_size: u32,
        telemetry_address: u32,
        telemetry_size: u32,
        metadata_address: u32,
        metadata_size: u32,
        streams: &[StreamMetadata<'a>],
    ) -> usize {
        let mut sizer = crate::cbor::ConstCborSizer::new()
            .write_array_header(9)
            .write_str(chip)
            .write_u32(flash_write_size)
            .write_u32(flash_erase_size)
            .write_u32(stack_scan_limit)
            .write_u32(flash_start)
            .write_array_header(3)
            .write_array_header(3)
            .write_u32(0)
            .write_u32(fs_address)
            .write_u32(fs_size)
            .write_array_header(3)
            .write_u32(1)
            .write_u32(telemetry_address)
            .write_u32(telemetry_size)
            .write_array_header(3)
            .write_u32(2)
            .write_u32(metadata_address)
            .write_u32(metadata_size)
            .write_str(board_type)
            .write_str(bin_name)
            .write_array_header(streams.len());

        let mut s_idx = 0;
        while s_idx < streams.len() {
            let s = &streams[s_idx];
            sizer = sizer
                .write_array_header(8)
                .write_u32(s.id as u32)
                .write_str(s.name)
                .write_u32(s.protocol_version as u32)
                .write_u32(s.direction as u32)
                .write_u32(s.encoding as u32)
                .write_array_header(s.transports.len());

            let mut t_idx = 0;
            while t_idx < s.transports.len() {
                sizer = sizer.write_u32(s.transports[t_idx] as u32);
                t_idx += 1;
            }
            sizer = sizer.write_opt_u32(s.up_size).write_opt_u32(s.down_size);
            s_idx += 1;
        }

        sizer.prepend_crc16().len
    }

    /// Serialize deferred ELF string, partition, and stream metadata into `out`, returning `(written_len, crc16)`.
    #[allow(clippy::too_many_arguments)]
    pub const fn serialize_elf_table_into(
        chip: &'a str,
        board_type: &'a str,
        bin_name: &'a str,
        flash_write_size: u32,
        flash_erase_size: u32,
        stack_scan_limit: u32,
        flash_start: u32,
        fs_address: u32,
        fs_size: u32,
        telemetry_address: u32,
        telemetry_size: u32,
        metadata_address: u32,
        metadata_size: u32,
        streams: &[StreamMetadata<'a>],
        out: &mut [u8],
    ) -> (usize, u16) {
        let mut w = crate::cbor::SliceCborWriter::new(out);
        w.write_array_header(9);
        w.write_str(chip);
        w.write_u32(flash_write_size);
        w.write_u32(flash_erase_size);
        w.write_u32(stack_scan_limit);
        w.write_u32(flash_start);
        w.write_array_header(3);
        // FS partition (kind = 0)
        w.write_array_header(3);
        w.write_u32(0);
        w.write_u32(fs_address);
        w.write_u32(fs_size);
        // Telemetry partition (kind = 1)
        w.write_array_header(3);
        w.write_u32(1);
        w.write_u32(telemetry_address);
        w.write_u32(telemetry_size);
        // Non-volatile Metadata partition (kind = 2)
        w.write_array_header(3);
        w.write_u32(2);
        w.write_u32(metadata_address);
        w.write_u32(metadata_size);
        w.write_str(board_type);
        w.write_str(bin_name);
        w.write_array_header(streams.len());

        let mut s_idx = 0;
        while s_idx < streams.len() {
            let s = &streams[s_idx];
            w.write_array_header(8);
            w.write_u32(s.id as u32);
            w.write_str(s.name);
            w.write_u32(s.protocol_version as u32);
            w.write_u32(s.direction as u32);
            w.write_u32(s.encoding as u32);
            w.write_array_header(s.transports.len());

            let mut t_idx = 0;
            while t_idx < s.transports.len() {
                w.write_u32(s.transports[t_idx] as u32);
                t_idx += 1;
            }
            w.write_opt_u32(s.up_size);
            w.write_opt_u32(s.down_size);
            s_idx += 1;
        }

        let crc = w.prepend_crc16();
        (w.len(), crc)
    }

    /// Statically serialize deferred ELF metadata into an exact-sized `[u8; CAP]` array alongside its CRC-16.
    #[allow(clippy::too_many_arguments)]
    pub const fn serialize_elf_table<const CAP: usize>(
        chip: &'a str,
        board_type: &'a str,
        bin_name: &'a str,
        flash_write_size: u32,
        flash_erase_size: u32,
        stack_scan_limit: u32,
        flash_start: u32,
        fs_address: u32,
        fs_size: u32,
        telemetry_address: u32,
        telemetry_size: u32,
        metadata_address: u32,
        metadata_size: u32,
        streams: &[StreamMetadata<'a>],
    ) -> ([u8; CAP], u16) {
        let mut buf = [0u8; CAP];
        let (written, crc) = Self::serialize_elf_table_into(
            chip,
            board_type,
            bin_name,
            flash_write_size,
            flash_erase_size,
            stack_scan_limit,
            flash_start,
            fs_address,
            fs_size,
            telemetry_address,
            telemetry_size,
            metadata_address,
            metadata_size,
            streams,
            &mut buf,
        );
        assert!(written == CAP);
        (buf, crc)
    }

    /// Build both the compact `<= 12`-byte `.program_metadata` header and dynamically sized
    /// `.program_metadata_elf` `Vec<u8>` table on host without any fixed buffer limit.
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    #[allow(clippy::too_many_arguments)]
    pub fn serialize_pair(
        chip: &'a str,
        board_type: &'a str,
        bin_name: &'a str,
        release_build: bool,
        trace_mode: FirmwareTraceMode,
        flash_write_size: u32,
        flash_erase_size: u32,
        stack_scan_limit: u32,
        flash_start: u32,
        fs_address: u32,
        fs_size: u32,
        telemetry_address: u32,
        telemetry_size: u32,
        metadata_address: u32,
        metadata_size: u32,
        streams: &[StreamMetadata<'a>],
    ) -> (
        crate::cbor::ConstCborWriter<COMPACT_PROGRAM_METADATA_CAP>,
        Vec<u8>,
    ) {
        let exact_len = Self::measure_elf_table(
            chip,
            board_type,
            bin_name,
            flash_write_size,
            flash_erase_size,
            stack_scan_limit,
            flash_start,
            fs_address,
            fs_size,
            telemetry_address,
            telemetry_size,
            metadata_address,
            metadata_size,
            streams,
        );
        let mut elf_bytes = vec![0u8; exact_len];
        let (written, elf_crc) = Self::serialize_elf_table_into(
            chip,
            board_type,
            bin_name,
            flash_write_size,
            flash_erase_size,
            stack_scan_limit,
            flash_start,
            fs_address,
            fs_size,
            telemetry_address,
            telemetry_size,
            metadata_address,
            metadata_size,
            streams,
            &mut elf_bytes,
        );
        debug_assert_eq!(written, exact_len);
        let board_crc = crate::cbor::crc16_ccitt(board_type.as_bytes());
        let compact_writer =
            ProgramMetadataCompact::serialize(elf_crc, board_crc, release_build, trace_mode);
        (compact_writer, elf_bytes)
    }
}

/// Type alias for an Embassy channel.
pub type Channel<M, T, const N: usize> = embassy_sync::channel::Channel<M, T, N>;

/// Type alias for an Embassy channel Sender.
pub type Sender<'a, M, T, const N: usize> = embassy_sync::channel::Sender<'a, M, T, N>;

/// Type alias for an Embassy channel Receiver.
pub type Receiver<'a, M, T, const N: usize> = embassy_sync::channel::Receiver<'a, M, T, N>;

/// Reasons why the system may be trapped in low-power boot state.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[repr(u32)]
pub enum BootTrapReason {
    /// Battery check pending/failing upon boot.
    Battery = 1 << 0,
    /// Thermal check pending/failing upon boot.
    Thermal = 1 << 1,
}

/// Error indicating that an invalid boot trap mask was configured.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct InvalidBootTrapMask;

/// A type-safe mutable bitmask vector representing active boot traps.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct BootTrapMask(u32);

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl core::fmt::Debug for BootTrapMask {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("BootTrapMask").field(&self.0).finish()
    }
}

impl BootTrapMask {
    /// Validates that only known BootTrapReason bits are set in the mask.
    pub const fn validate(&self) -> Result<(), InvalidBootTrapMask> {
        let valid_bits = (BootTrapReason::Battery as u32) | (BootTrapReason::Thermal as u32);
        if (self.0 & !valid_bits) != 0 {
            Err(InvalidBootTrapMask)
        } else {
            Ok(())
        }
    }

    /// Creates a new empty BootTrapMask.
    pub const fn new() -> Self {
        Self(0)
    }

    /// Creates a BootTrapMask with a raw bitmask value.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Checks if any boot traps are active.
    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }

    /// Checks if a specific boot trap is active.
    pub const fn has(&self, reason: BootTrapReason) -> bool {
        (self.0 & (reason as u32)) != 0
    }

    /// Adds a boot trap to the mask.
    pub fn add(&mut self, reason: BootTrapReason) {
        self.0 |= reason as u32;
    }

    /// Removes a boot trap from the mask.
    pub fn remove(&mut self, reason: BootTrapReason) {
        self.0 &= !(reason as u32);
    }

    /// Returns the raw bitmask value.
    pub const fn raw(&self) -> u32 {
        self.0
    }
}

/// Actions sent by the thermal controller to the system controller.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub enum ThermalUpdateAction {
    /// Clear the thermal boot trap.
    ClearBootTrap,
    /// Alert triggered due to critical temperature.
    AlertTriggered,
    /// Temperature reading update in milli-Celsius.
    TemperatureUpdated(i32),
}

/// Result of a thermal update transition.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ThermalTransitionResult {
    /// The next system status if a transition occurred.
    pub next_status: Option<model::types::SystemStatus>,
    /// Whether the transition requires clearing wake locks.
    pub clear_wake_locks: bool,
}

/// Processor Core Identifier.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum CpuId {
    /// Core 0 (Primary)
    Core0 = 0,
    /// Core 1 (Secondary)
    #[cfg(feature = "dual-core")]
    Core1 = 1,
}

impl CpuId {
    /// Convert a raw usize to CpuId if valid.
    pub const fn from_usize(val: usize) -> Option<Self> {
        match val {
            0 => Some(CpuId::Core0),
            #[cfg(feature = "dual-core")]
            1 => Some(CpuId::Core1),
            _ => None,
        }
    }
}

#[repr(C, align(256))]
/// Target-agnostic wrapper for a multicore execution stack.
pub struct MulticoreStack<const SIZE: usize> {
    /// The stack memory buffer.
    pub mem: [u32; SIZE],
}

impl<const SIZE: usize> Default for MulticoreStack<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SIZE: usize> MulticoreStack<SIZE> {
    /// Creates a new stack.
    pub const fn new() -> Self {
        Self { mem: [0; SIZE] }
    }

    /// Returns the address of the top of the stack.
    pub fn stack_top(&self) -> u32 {
        let base = self as *const Self as u32;
        base + (SIZE * 4) as u32
    }

    /// Returns the address of the bottom of the stack.
    pub fn stack_bottom(&self) -> u32 {
        self as *const Self as u32
    }
}

/// Trait representing execution and stall monitoring capabilities for a core.
pub trait CoreMonitor {
    /// Perform the liveness check.
    fn check_liveness(&self, cpu_id: CpuId);
    /// Retrieve the last executor progress timestamp.
    fn last_progress(&self) -> u32;
    /// Update the executor progress timestamp.
    fn update_progress(&self, now_ms: u32);
    /// Check if stuck task detection is enabled.
    fn is_enabled(&self) -> bool;
    /// Check if stuck task has been detected.
    fn is_stuck(&self) -> bool;
    /// Check if the core has panicked.
    fn is_panicked(&self) -> bool;
    /// Set the panicked flag.
    fn set_panicked(&self, panicked: bool);
    /// Retrieve the CPU ID configured for this core.
    fn cpuid(&self) -> CpuId;
}

/// Health and execution status tracking for a CPU core.
pub struct CoreStatus {
    /// The CPU ID assigned to this core status.
    pub cpu_id: CpuId,
    /// Keeps track of the last time the executor made progress.
    pub last_executor_progress: core::sync::atomic::AtomicU32,
    /// Controls whether stuck task detection is enabled.
    pub stuck_detection_enabled: core::sync::atomic::AtomicBool,
    /// Tracks if a stuck task has been detected.
    pub stuck_detected: core::sync::atomic::AtomicBool,
    /// Flag indicating if the core has panicked.
    pub panicked: core::sync::atomic::AtomicBool,
    /// Stuck task detection timeout in milliseconds.
    pub timeout_ms: core::sync::atomic::AtomicU32,
    /// Warning threshold percentage.
    pub warn_threshold_pct: core::sync::atomic::AtomicU32,
    /// Last warning timestamp.
    pub last_warn_time_ms: core::sync::atomic::AtomicU32,
    /// Cached system clock frequency in Hz.
    pub sys_clock_hz: core::sync::atomic::AtomicU32,
    /// Tracks if host mock monitor thread is spawned for this core.
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    pub mock_thread_spawned: core::sync::atomic::AtomicBool,
}

impl CoreStatus {
    /// Create a new CoreStatus initialized with a specific CPU ID.
    pub const fn new(cpu_id: CpuId) -> Self {
        Self {
            cpu_id,
            last_executor_progress: core::sync::atomic::AtomicU32::new(0),
            stuck_detection_enabled: core::sync::atomic::AtomicBool::new(true),
            stuck_detected: core::sync::atomic::AtomicBool::new(false),
            panicked: core::sync::atomic::AtomicBool::new(false),
            timeout_ms: core::sync::atomic::AtomicU32::new(10_000),
            warn_threshold_pct: core::sync::atomic::AtomicU32::new(80),
            last_warn_time_ms: core::sync::atomic::AtomicU32::new(0),
            sys_clock_hz: core::sync::atomic::AtomicU32::new(125_000_000),
            #[cfg(not(all(target_arch = "arm", target_os = "none")))]
            mock_thread_spawned: core::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Create a new empty CoreStatus.
    pub const fn new_empty() -> Self {
        Self::new(CpuId::Core0)
    }
}

/// A type-safe range wrapper representing the entire flash storage range.
#[derive(Clone, PartialEq, Eq)]
pub struct FlashRange(pub core::ops::Range<u32>);

/// A type-safe range wrapper representing a map partition range.
#[derive(Clone, PartialEq, Eq)]
pub struct MapFilesystem(pub core::ops::Range<u32>);

/// A type-safe range wrapper representing a queue partition range.
#[derive(Clone, PartialEq, Eq)]
pub struct QueueFilesystem(pub core::ops::Range<u32>);

/// Compile-time static assertions for flash storage partitions.
#[macro_export]
macro_rules! assert_partitions {
    (
        storage_range: ($storage_start:expr, $storage_end:expr),
        partition_ranges: [
            $( ($p_start:expr, $p_end:expr) ),+ $(,)?
        ]
    ) => {
        const _: () = {
            assert!(
                $storage_start < $storage_end,
                "Storage partition range is invalid"
            );

            let ranges: &[(u32, u32)] = &[ $( ($p_start, $p_end) ),+ ];
            let mut i = 0;
            while i < ranges.len() {
                let (s_i, e_i) = ranges[i];
                assert!(s_i >= $storage_start, "Partition starts before storage partition");
                assert!(e_i <= $storage_end, "Partition ends after storage partition");
                assert!(s_i < e_i, "Partition range is invalid");

                let mut j = i + 1;
                while j < ranges.len() {
                    let (s_j, e_j) = ranges[j];
                    assert!(e_i <= s_j || e_j <= s_i, "Partitions overlap!");
                    j += 1;
                }
                i += 1;
            }
        };
    };
}

/// Macro to define the embedded `.program_metadata` descriptor block for O(1) host autodetect.
#[macro_export]
macro_rules! define_project_metadata {
    (
        chip: $chip:expr,
        board_type: $board_type:expr,
        flash_base: $flash_base:expr,
        flash_write_size: $flash_write_size:expr,
        flash_erase_size: $flash_erase_size:expr,
        fs_start: $fs_start:expr,
        fs_end: $fs_end:expr,
        telemetry_start: $telemetry_start:expr,
        telemetry_end: $telemetry_end:expr,
        metadata_start: $metadata_start:expr,
        metadata_end: $metadata_end:expr,
        streams: $streams:expr $(,)?
    ) => {
        const ELF_METADATA_BIN_NAME: &str = match option_env!("CARGO_BIN_NAME") {
            Some(bin) => bin,
            None => env!("CARGO_PKG_NAME"),
        };

        const ELF_METADATA_LEN: usize = $crate::types::ProjectMetadata::measure_elf_table(
            $chip,
            $board_type,
            ELF_METADATA_BIN_NAME,
            $flash_write_size as u32,
            $flash_erase_size as u32,
            $crate::types::STACK_SCAN_LIMIT,
            $flash_base as u32,
            $flash_base + $fs_start,
            $fs_end - $fs_start,
            $flash_base + $telemetry_start,
            $telemetry_end - $telemetry_start,
            $flash_base + $metadata_start,
            $metadata_end - $metadata_start,
            $streams,
        );

        const ELF_METADATA_PAIR: ([u8; ELF_METADATA_LEN], u16) =
            $crate::types::ProjectMetadata::serialize_elf_table::<ELF_METADATA_LEN>(
                $chip,
                $board_type,
                ELF_METADATA_BIN_NAME,
                $flash_write_size as u32,
                $flash_erase_size as u32,
                $crate::types::STACK_SCAN_LIMIT,
                $flash_base as u32,
                $flash_base + $fs_start,
                $fs_end - $fs_start,
                $flash_base + $telemetry_start,
                $telemetry_end - $telemetry_start,
                $flash_base + $metadata_start,
                $metadata_end - $metadata_start,
                $streams,
            );

        const METADATA_WRITER: $crate::cbor::ConstCborWriter<
            { $crate::types::COMPACT_PROGRAM_METADATA_CAP },
        > = $crate::types::ProgramMetadataCompact::serialize(
            ELF_METADATA_PAIR.1,
            $crate::cbor::crc16_ccitt($board_type.as_bytes()),
            !cfg!(debug_assertions),
            $crate::types::FirmwareTraceMode::active(),
        );

        /// Compact `<= 12`-byte project metadata header placed in the `.program_metadata` flash section.
        #[used]
        #[no_mangle]
        #[cfg_attr(
            all(target_arch = "arm", target_os = "none"),
            link_section = ".program_metadata"
        )]
        pub static PROJECT_METADATA: [u8; METADATA_WRITER.len] =
            $crate::cbor::extract_bytes(METADATA_WRITER.buf);

        /// Exact-sized deferred string, partition & stream table stored only inside `.program_metadata_elf` (`0 (INFO)`).
        #[used]
        #[no_mangle]
        #[cfg_attr(
            all(target_arch = "arm", target_os = "none"),
            link_section = ".program_metadata_elf"
        )]
        pub static PROJECT_METADATA_ELF: [u8; ELF_METADATA_LEN] = ELF_METADATA_PAIR.0;

        /// Anchor symbol to statically enforce define_project_metadata invocation.
        #[used]
        #[no_mangle]
        pub static PROJECT_METADATA_ANCHOR: u8 = 0x42;
    };
}

/// Macro to statically assert that a list of expressions (e.g., thresholds) are in strictly ascending order.
#[macro_export]
macro_rules! assert_ascending {
    ($first:expr, $second:expr $(, $rest:expr)* $(,)?) => {
        const _: () = {
            assert!($first < $second, "Thresholds must be strictly ascending");
        };
        $crate::assert_ascending!($second $(, $rest)*);
    };
    ($last:expr $(,)?) => {};
}

/// A guard that locks the shared filesystem scratch buffer for exclusive access.
/// Releases the lock when dropped.
pub struct FsBufferGuard<'a> {
    buffer: *mut [u8],
    lock: &'a core::cell::Cell<bool>,
}

unsafe impl<'a> Send for FsBufferGuard<'a> {}
unsafe impl<'a> Sync for FsBufferGuard<'a> {}

impl<'a> core::ops::Deref for FsBufferGuard<'a> {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.buffer }
    }
}

impl<'a> core::ops::DerefMut for FsBufferGuard<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.buffer }
    }
}

impl<'a> Drop for FsBufferGuard<'a> {
    fn drop(&mut self) {
        self.lock.set(false);
    }
}

impl<'a> FsBufferGuard<'a> {
    /// Create a new `FsBufferGuard`.
    ///
    /// # Safety
    /// The caller must ensure that only one guard is created at any time,
    /// and that the pointer remains valid.
    pub unsafe fn new(buffer: *mut [u8], lock: &'a core::cell::Cell<bool>) -> Self {
        Self { buffer, lock }
    }

    /// Retrieve the underlying static buffer reference.
    ///
    /// # Safety
    /// The caller must ensure that the returned static reference is not stored
    /// or used after this guard is dropped.
    pub unsafe fn as_static_mut(&mut self) -> &'static mut [u8] {
        &mut *self.buffer
    }
}

/// Actions that can be mapped from gestures.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum GestureAction {
    /// No action.
    None,
    /// Toggle system power state (Active <-> PowerDown).
    TogglePower,
}

/// Action returned by the proximity feature update.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub enum ProximityAction {
    /// No action.
    None,
    /// Acquire system wake lock.
    AcquireWakeLock,
    /// Release system wake lock.
    ReleaseWakeLock,
    /// Wake system if asleep.
    WakeSystem,
}

/// Battery status summary passed to features and stored on the system controller.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct BatteryStatus {
    /// True if the battery level is critically low.
    pub battery_critical: bool,
    /// True if the charger is connected and charging.
    pub charger_connected: bool,
    /// The mapped LED state for the current state of charge.
    pub soc_led_state: SystemLedState,
}

/// Device activity support status in the current system state.
#[derive(Clone, Copy)]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct DeviceSupport {
    /// True if motor is supported.
    pub motor: bool,
    /// True if battery monitoring is supported.
    pub battery: bool,
    /// True if proximity sensors are supported.
    pub proximity: bool,
    /// True if led is supported.
    pub led: bool,
    /// True if thermal monitoring is supported.
    pub thermal: bool,
}

/// Safely get a mutable reference to a static Option variable.
#[macro_export]
macro_rules! get_static_mut {
    ($static_name:ident) => {
        unsafe { &mut *core::ptr::addr_of_mut!($static_name) }
            .as_mut()
            .unwrap()
    };
}

/// Safely take the value out of a static Option variable.
#[macro_export]
macro_rules! take_static_mut {
    ($static_name:ident) => {
        unsafe { &mut *core::ptr::addr_of_mut!($static_name) }
            .take()
            .unwrap()
    };
}

/// Helper macro to define safe global getters for static mutable variables.
#[macro_export]
macro_rules! define_static_mut_getters {
    ($($fn_name:ident, $static_name:ident, $type:ty;)*) => {
        $(
            #[cfg(all(target_arch = "arm", target_os = "none"))]
            /// Safely get a reference to the active controller.
            pub fn $fn_name() -> &'static mut $type {
                $crate::get_static_mut!($static_name)
            }
        )*
    };
}

/// Helper macro to define safe global getters for Core 1 once-lock variables.
#[macro_export]
macro_rules! define_core1_getters {
    ($($fn_name:ident, $lock_name:ident, $type:ty;)*) => {
        $(
            #[cfg(all(target_arch = "arm", target_os = "none"))]
            /// Safely get a reference to the active Core 1 controller.
            pub async fn $fn_name() -> &'static mut $type {
                unsafe { &mut *(*$lock_name.wait().await as *mut $type) }
            }
        )*
    };
}
