//! SWD memory-mapped wire transport (`_XER_WIRE` wrapping `_SEGGER_RTT`) over `probe-rs` or `host_debug` GDB bridge.

use crate::events::TargetBootStatusReport;
use crate::transports::WireHostTransport;
use platform::types::WireTransportKind;
use platform::wire::{
    XER_WIRE_HEADER_VERSION, XER_WIRE_MAGIC, XER_WIRE_SYMBOL_NAME, XER_WIRE_TARGET_BYTES,
};
use probe_rs::probe::list::Lister;
use probe_rs::MemoryInterface as _;
use std::path::Path;
use tool_common::GdbClient;

/// Magic header prefix of the underlying `_SEGGER_RTT` control block (`"SEGGER RTT"`).
pub const RTT_CONTROL_BLOCK_MAGIC: &[u8; 10] = b"SEGGER RTT";

/// Number of zero bytes written over `_SEGGER_RTT` prior to `--reset` (`96` bytes).
pub const RTT_RESET_WIPE_BYTES: usize = 96;

/// Number of zero bytes written over `_XER_WIRE` prior to `--reset` (`32` bytes).
pub const XER_WIRE_RESET_WIPE_BYTES: usize = XER_WIRE_TARGET_BYTES;

/// Abstract non-halting target memory read/write interface (`probe-rs`, `GdbClient`, or mock SRAM).
pub trait TargetAccess {
    /// Read `buf.len()` bytes starting at `addr` in target memory.
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String>;

    /// Write `buf` to target memory starting at `addr`.
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String>;
}

impl TargetAccess for GdbClient {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.read_mem(addr, buf)
    }

    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String> {
        self.write_mem(addr, buf)
    }
}

/// Borrowed `GdbClient` adapter implementing [`TargetAccess`].
pub struct GdbTargetWrapper<'a> {
    /// Active TCP RSP client connected to `host_debug`'s `:50000` memory bridge.
    pub client: &'a mut GdbClient,
}

impl TargetAccess for GdbTargetWrapper<'_> {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        self.client.read_mem(addr, buf)
    }

    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String> {
        self.client.write_mem(addr, buf)
    }
}

/// Owned `probe_rs::Core` wrapper performing word-aligned 32-bit SWD bulk reads.
pub struct ProbeRsCoreAccess<'b> {
    core_ptr: *mut probe_rs::Core<'b>,
    _phantom: std::marker::PhantomData<&'b mut probe_rs::Core<'b>>,
}

impl<'b> ProbeRsCoreAccess<'b> {
    /// Wrap a `probe_rs::Core` whose parent `Session` outlives this wrapper.
    pub fn new(core: probe_rs::Core<'b>) -> Self {
        let core_box = Box::new(core);
        Self {
            core_ptr: Box::into_raw(core_box),
            _phantom: std::marker::PhantomData,
        }
    }
}

impl Drop for ProbeRsCoreAccess<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = Box::from_raw(self.core_ptr);
        }
    }
}

impl TargetAccess for ProbeRsCoreAccess<'_> {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        if buf.is_empty() {
            return Ok(());
        }
        let core = unsafe { &mut *self.core_ptr };
        let head_len = ((4 - (addr as usize & 3)) & 3).min(buf.len());
        if head_len > 0 {
            core.read_8(addr, &mut buf[..head_len])
                .map_err(|e| format!("{:?}", e))?;
        }
        let body_bytes = &mut buf[head_len..];
        let word_count = body_bytes.len() / 4;
        if word_count > 0 {
            let mut words = vec![0u32; word_count];
            core.read_32(addr + head_len as u64, &mut words)
                .map_err(|e| format!("{:?}", e))?;
            for (idx, &w) in words.iter().enumerate() {
                let off = idx * 4;
                body_bytes[off..off + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
        let tail_offset = head_len + word_count * 4;
        if tail_offset < buf.len() {
            core.read_8(addr + tail_offset as u64, &mut buf[tail_offset..])
                .map_err(|e| format!("{:?}", e))?;
        }
        Ok(())
    }

    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String> {
        let core = unsafe { &mut *self.core_ptr };
        core.write_8(addr, buf).map_err(|e| format!("{:?}", e))?;
        core.flush().map_err(|e| format!("{:?}", e))
    }
}

/// Parsed descriptor for a single `_SEGGER_RTT` ring buffer channel in target SRAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RttChannel {
    name: String,
    buffer_ptr: u64,
    size: usize,
    write_offset_ptr: u64,
    read_offset_ptr: u64,
    flags_offset_ptr: u64,
}

impl RttChannel {
    /// Return the channel's NUL-terminated identifier string if non-empty.
    pub fn name(&self) -> Option<&str> {
        if self.name.is_empty() {
            None
        } else {
            Some(&self.name)
        }
    }

    /// Return the ring buffer byte capacity.
    pub const fn size(&self) -> usize {
        self.size
    }

    /// Target SRAM address of the channel's `flags` word.
    pub const fn flags_offset_ptr(&self) -> u64 {
        self.flags_offset_ptr
    }

    /// Return `true` when `write == read` in target SRAM.
    pub fn is_empty<T: TargetAccess + ?Sized>(&self, target: &mut T) -> Result<bool, String> {
        if self.read_offset_ptr == self.write_offset_ptr + 4 {
            let mut offsets = [0u8; 8];
            target.read_mem(self.write_offset_ptr, &mut offsets)?;
            return Ok(offsets[0..4] == offsets[4..8]);
        }
        let mut wr_bytes = [0u8; 4];
        let mut rd_bytes = [0u8; 4];
        target.read_mem(self.write_offset_ptr, &mut wr_bytes)?;
        target.read_mem(self.read_offset_ptr, &mut rd_bytes)?;
        Ok(wr_bytes == rd_bytes)
    }

    /// Read the 32-bit `flags` word of this channel.
    pub fn read_flags<T: TargetAccess + ?Sized>(&self, target: &mut T) -> Result<u32, String> {
        let mut flag_bytes = [0u8; 4];
        target.read_mem(self.flags_offset_ptr, &mut flag_bytes)?;
        Ok(u32::from_le_bytes(flag_bytes))
    }

    /// Read `(is_empty, flags)` in a single 12-byte contiguous SWD read when offsets are adjacent.
    pub fn read_empty_and_flags<T: TargetAccess + ?Sized>(
        &self,
        target: &mut T,
    ) -> Result<(bool, u32), String> {
        if self.read_offset_ptr == self.write_offset_ptr + 4
            && self.flags_offset_ptr == self.write_offset_ptr + 8
        {
            let mut raw = [0u8; 12];
            target.read_mem(self.write_offset_ptr, &mut raw)?;
            let is_empty = raw[0..4] == raw[4..8];
            let flags = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
            return Ok((is_empty, flags));
        }
        Ok((self.is_empty(target)?, self.read_flags(target)?))
    }

    /// Drain up to `buf.len()` unread bytes from the target ring buffer and advance `read`.
    pub fn read<T: TargetAccess + ?Sized>(
        &self,
        target: &mut T,
        buf: &mut [u8],
    ) -> Result<usize, String> {
        let (write, read) = if self.read_offset_ptr == self.write_offset_ptr + 4 {
            let mut offsets = [0u8; 8];
            target.read_mem(self.write_offset_ptr, &mut offsets)?;
            (
                u32::from_le_bytes([offsets[0], offsets[1], offsets[2], offsets[3]]) as usize,
                u32::from_le_bytes([offsets[4], offsets[5], offsets[6], offsets[7]]) as usize,
            )
        } else {
            let mut wr_bytes = [0u8; 4];
            let mut rd_bytes = [0u8; 4];
            target.read_mem(self.write_offset_ptr, &mut wr_bytes)?;
            target.read_mem(self.read_offset_ptr, &mut rd_bytes)?;
            (
                u32::from_le_bytes(wr_bytes) as usize,
                u32::from_le_bytes(rd_bytes) as usize,
            )
        };

        if write >= self.size || read >= self.size {
            return Err(format!(
                "Corrupt RTT ring cursors (write={}, read={}, size={})",
                write, read, self.size
            ));
        }
        if write == read {
            return Ok(0);
        }

        let buf_len = buf.len();
        let len = if write > read {
            let bytes_to_read = std::cmp::min(buf_len, write - read);
            target.read_mem(self.buffer_ptr + read as u64, &mut buf[..bytes_to_read])?;
            bytes_to_read
        } else {
            let first_part = self.size - read;
            if buf_len <= first_part {
                target.read_mem(self.buffer_ptr + read as u64, &mut buf[..buf_len])?;
                buf_len
            } else {
                target.read_mem(self.buffer_ptr + read as u64, &mut buf[..first_part])?;
                let second_part = std::cmp::min(buf_len - first_part, write);
                target.read_mem(
                    self.buffer_ptr,
                    &mut buf[first_part..first_part + second_part],
                )?;
                first_part + second_part
            }
        };

        let new_read = (read + len) % self.size;
        target.write_mem(self.read_offset_ptr, &u32::to_le_bytes(new_read as u32))?;
        Ok(len)
    }

    /// Write up to `buf.len()` bytes into the target down-channel ring buffer and advance `write`.
    pub fn write<T: TargetAccess + ?Sized>(
        &self,
        target: &mut T,
        buf: &[u8],
    ) -> Result<usize, String> {
        let (write, read) = if self.read_offset_ptr == self.write_offset_ptr + 4 {
            let mut offsets = [0u8; 8];
            target.read_mem(self.write_offset_ptr, &mut offsets)?;
            (
                u32::from_le_bytes([offsets[0], offsets[1], offsets[2], offsets[3]]) as usize,
                u32::from_le_bytes([offsets[4], offsets[5], offsets[6], offsets[7]]) as usize,
            )
        } else {
            let mut wr_bytes = [0u8; 4];
            let mut rd_bytes = [0u8; 4];
            target.read_mem(self.write_offset_ptr, &mut wr_bytes)?;
            target.read_mem(self.read_offset_ptr, &mut rd_bytes)?;
            (
                u32::from_le_bytes(wr_bytes) as usize,
                u32::from_le_bytes(rd_bytes) as usize,
            )
        };

        if write >= self.size || read >= self.size {
            return Err(format!(
                "Corrupt RTT down-ring cursors (write={}, read={}, size={})",
                write, read, self.size
            ));
        }

        let available = if read > write {
            read - write - 1
        } else {
            self.size - 1 - (write - read)
        };
        if available == 0 {
            return Ok(0);
        }

        let len = std::cmp::min(buf.len(), available);
        if write + len <= self.size {
            target.write_mem(self.buffer_ptr + write as u64, &buf[..len])?;
        } else {
            let first_part = self.size - write;
            target.write_mem(self.buffer_ptr + write as u64, &buf[..first_part])?;
            let second_part = len - first_part;
            target.write_mem(self.buffer_ptr, &buf[first_part..first_part + second_part])?;
        }

        let new_write = (write + len) % self.size;
        target.write_mem(self.write_offset_ptr, &u32::to_le_bytes(new_write as u32))?;
        Ok(len)
    }
}

fn read_elf_addr(file: &object::File, addr: u64, len: usize) -> Option<Vec<u8>> {
    use object::{Object, ObjectSection};
    for section in file.sections() {
        let start = section.address();
        let size = section.size();
        if addr >= start && addr < start + size {
            if let Ok(data) = section.data() {
                let offset = (addr - start) as usize;
                let end = (offset + len).min(data.len());
                return Some(data[offset..end].to_vec());
            }
        }
    }
    None
}

/// Parsed live `_XER_WIRE` control block resolved from target SRAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedXerWireBlock {
    /// Layout version (`1`).
    pub header_version: u16,
    /// Active runtime-negotiated maximum payload MTU in bytes.
    pub negotiated_mtu: u16,
    /// Cumulative outbound frames dropped on full up-ring.
    pub dropped_up_frames: u32,
    /// Target pointer to `_SEGGER_RTT`.
    pub rtt_header_ptr: u64,
    /// Validated up-channel ring descriptor (`_SEGGER_RTT.up_channels[0]`).
    pub up_channel: RttChannel,
    /// Validated down-channel ring descriptor (`_SEGGER_RTT.down_channels[0]`).
    pub down_channel: RttChannel,
}

/// Parse and verify `_SEGGER_RTT` channel descriptors at `rtt_symbol_addr` in target SRAM.
pub fn parse_rtt_channels<T: TargetAccess + ?Sized>(
    target: &mut T,
    rtt_symbol_addr: u64,
    elf_file: Option<&object::File>,
) -> Result<(Vec<RttChannel>, Vec<RttChannel>), String> {
    let mut initial_header = [0u8; 24];
    target.read_mem(rtt_symbol_addr, &mut initial_header)?;

    if &initial_header[..RTT_CONTROL_BLOCK_MAGIC.len()] != RTT_CONTROL_BLOCK_MAGIC {
        return Err(
            "RTT control block header magic ('SEGGER RTT') not yet initialized".to_string(),
        );
    }

    let max_up = u32::from_le_bytes([
        initial_header[16],
        initial_header[17],
        initial_header[18],
        initial_header[19],
    ]) as usize;
    let max_down = u32::from_le_bytes([
        initial_header[20],
        initial_header[21],
        initial_header[22],
        initial_header[23],
    ]) as usize;

    if max_up == 0 || max_up > 16 || max_down == 0 || max_down > 16 {
        return Err(format!(
            "RTT control block has invalid channel counts: up={}, down={}",
            max_up, max_down
        ));
    }

    let full_size = 24 + 24 * max_up + 24 * max_down;
    let mut header = vec![0u8; full_size];
    target.read_mem(rtt_symbol_addr, &mut header)?;

    if &header[..RTT_CONTROL_BLOCK_MAGIC.len()] != RTT_CONTROL_BLOCK_MAGIC {
        return Err("RTT control block header changed during read".to_string());
    }

    let expected_elf_header = elf_file
        .and_then(|elf| read_elf_addr(elf, rtt_symbol_addr, full_size))
        .filter(|bytes| bytes.len() == full_size && bytes.starts_with(RTT_CONTROL_BLOCK_MAGIC));

    let decode_chan = |target_ref: &mut T,
                       hdr: &[u8],
                       off: usize,
                       dir_label: &str|
     -> Result<RttChannel, String> {
        let chunk = &hdr[off..off + 24];
        if let Some(ref exp) = expected_elf_header {
            if chunk[0..12] != exp[off..off + 12] {
                return Err(format!(
                    "Target SRAM RTT {}-channel descriptor does not match active ELF (.data not yet copied)",
                    dir_label
                ));
            }
        }
        let name_ptr = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as u64;
        let buffer_ptr = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        let size = u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]) as usize;
        if name_ptr != 0 && (buffer_ptr == 0 || size == 0 || size > 1024 * 1024) {
            return Err(format!(
                "Target RTT {}-channel buffer pointer/size not yet initialized",
                dir_label
            ));
        }
        let mut name = String::new();
        if name_ptr != 0 {
            let mut resolved = false;
            if let Some(elf) = elf_file {
                if let Some(bytes) = read_elf_addr(elf, name_ptr, 32) {
                    if let Some(pos) = bytes.iter().position(|&b| b == 0) {
                        name = String::from_utf8_lossy(&bytes[..pos]).into_owned();
                        resolved = true;
                    }
                }
            }
            if !resolved {
                let mut name_buf = [0u8; 32];
                if target_ref.read_mem(name_ptr, &mut name_buf).is_ok() {
                    if let Some(pos) = name_buf.iter().position(|&b| b == 0) {
                        name = String::from_utf8_lossy(&name_buf[..pos]).into_owned();
                    }
                }
            }
        }
        Ok(RttChannel {
            name,
            buffer_ptr,
            size,
            write_offset_ptr: rtt_symbol_addr + off as u64 + 12,
            read_offset_ptr: rtt_symbol_addr + off as u64 + 16,
            flags_offset_ptr: rtt_symbol_addr + off as u64 + 20,
        })
    };

    let mut up_channels = Vec::with_capacity(max_up);
    let mut down_channels = Vec::with_capacity(max_down);
    let mut offset = 24usize;
    for _ in 0..max_up {
        up_channels.push(decode_chan(target, &header, offset, "up")?);
        offset += 24;
    }
    for _ in 0..max_down {
        down_channels.push(decode_chan(target, &header, offset, "down")?);
        offset += 24;
    }

    Ok((up_channels, down_channels))
}

/// Parse and validate `_XER_WIRE` at `xer_wire_addr` alongside its wrapped `_SEGGER_RTT` channels.
pub fn parse_xer_wire_block<T: TargetAccess + ?Sized>(
    target: &mut T,
    xer_wire_addr: u64,
    elf_file: Option<&object::File>,
) -> Result<ParsedXerWireBlock, String> {
    let mut raw = [0u8; XER_WIRE_TARGET_BYTES];
    target.read_mem(xer_wire_addr, &mut raw)?;

    if raw[0..12] != XER_WIRE_MAGIC {
        return Err("_XER_WIRE magic ('XER_WIRE') not yet initialized in SRAM".to_string());
    }
    let header_version = u16::from_le_bytes([raw[12], raw[13]]);
    if header_version != XER_WIRE_HEADER_VERSION {
        return Err(format!(
            "Unsupported _XER_WIRE header_version {} (expected {})",
            header_version, XER_WIRE_HEADER_VERSION
        ));
    }
    let negotiated_mtu = u16::from_le_bytes([raw[14], raw[15]]);
    let dropped_up_frames = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]);
    let rtt_header_ptr = u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]) as u64;
    let up_chan_ptr = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]) as u64;
    let down_chan_ptr = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]) as u64;

    if let Some(elf) = elf_file {
        if let Some(exp) = read_elf_addr(elf, xer_wire_addr, XER_WIRE_TARGET_BYTES) {
            if exp.len() == XER_WIRE_TARGET_BYTES
                && exp[0..12] == XER_WIRE_MAGIC
                && raw[20..32] != exp[20..32]
            {
                return Err(
                    "Target SRAM _XER_WIRE channel pointers do not match active ELF (.data not yet copied)"
                        .to_string(),
                );
            }
        }
    }

    if rtt_header_ptr == 0
        || up_chan_ptr != rtt_header_ptr + 24
        || down_chan_ptr != rtt_header_ptr + 48
    {
        return Err(format!(
            "Invalid _XER_WIRE channel pointers (rtt=0x{:08X}, up=0x{:08X}, down=0x{:08X})",
            rtt_header_ptr, up_chan_ptr, down_chan_ptr
        ));
    }

    let (mut ups, mut downs) = parse_rtt_channels(target, rtt_header_ptr, elf_file)?;
    if ups.is_empty() || downs.is_empty() {
        return Err("_SEGGER_RTT wrapped by _XER_WIRE is missing channel 0".to_string());
    }

    Ok(ParsedXerWireBlock {
        header_version,
        negotiated_mtu,
        dropped_up_frames,
        rtt_header_ptr,
        up_channel: ups.remove(0),
        down_channel: downs.remove(0),
    })
}

/// Active SWD [`WireHostTransport`] backed by a [`ParsedXerWireBlock`] and a [`TargetAccess`] handle.
pub struct SwdWireChannelPair<T: TargetAccess> {
    target: T,
    wire_block: ParsedXerWireBlock,
    cached_last_flags: Option<u32>,
}

impl<T: TargetAccess> SwdWireChannelPair<T> {
    /// Construct a [`SwdWireChannelPair`] over `target` and `wire_block`.
    pub fn new(target: T, wire_block: ParsedXerWireBlock) -> Self {
        Self {
            target,
            wire_block,
            cached_last_flags: None,
        }
    }

    /// Enable `MODE_BLOCK_IF_FULL` (`2`) on `_SEGGER_RTT.up_channels[0].flags`.
    pub fn enable_blocking_up_mode(&mut self) -> Result<(), String> {
        self.target.write_mem(
            self.wire_block.up_channel.flags_offset_ptr(),
            &u32::to_le_bytes(2),
        )
    }

    /// Borrow the underlying [`TargetAccess`] mutably.
    pub fn target_mut(&mut self) -> &mut T {
        &mut self.target
    }

    /// Borrow the resolved [`ParsedXerWireBlock`].
    pub fn wire_block(&self) -> &ParsedXerWireBlock {
        &self.wire_block
    }
}

impl<T: TargetAccess> WireHostTransport for SwdWireChannelPair<T> {
    fn kind(&self) -> WireTransportKind {
        WireTransportKind::Swd
    }

    fn poll_up(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        self.wire_block.up_channel.read(&mut self.target, buf)
    }

    fn write_down(&mut self, framed_bytes: &[u8]) -> Result<usize, String> {
        self.wire_block
            .down_channel
            .write(&mut self.target, framed_bytes)
    }

    fn are_pipes_empty(&mut self) -> Result<(bool, bool), String> {
        let up_empty = self.wire_block.up_channel.is_empty(&mut self.target)?;
        let (down_empty, flags) = self
            .wire_block
            .down_channel
            .read_empty_and_flags(&mut self.target)?;
        self.cached_last_flags = Some(flags);
        Ok((up_empty, down_empty))
    }

    fn read_passive_status_flags(&mut self) -> Result<Option<u32>, String> {
        if let Some(flags) = self.cached_last_flags.take() {
            return Ok(Some(flags));
        }
        let flags = self.wire_block.down_channel.read_flags(&mut self.target)?;
        Ok(Some(flags))
    }
}

/// Inspect `_XER_WIRE` / `_SEGGER_RTT.down_channels[0].flags` over a [`TargetAccess`] handle.
pub fn inspect_swd_boot_status<T: TargetAccess + ?Sized>(
    target: &mut T,
    chip: &str,
    xer_wire_addr: Option<u64>,
    rtt_symbol_addr: u64,
    elf_file: Option<&object::File>,
) -> TargetBootStatusReport {
    if let Some(wire_addr) = xer_wire_addr {
        if let Ok(block) = parse_xer_wire_block(target, wire_addr, elf_file) {
            if let Ok(flags) = block.down_channel.read_flags(target) {
                return TargetBootStatusReport::from_rtt_flags(chip, flags);
            }
        }
    }
    match parse_rtt_channels(target, rtt_symbol_addr, elf_file) {
        Ok((_, down_channels)) => match down_channels
            .first()
            .and_then(|ch| ch.read_flags(target).ok())
        {
            Some(flags) => TargetBootStatusReport::from_rtt_flags(chip, flags),
            None => TargetBootStatusReport::reset_pending(chip),
        },
        Err(_) => TargetBootStatusReport::reset_pending(chip),
    }
}

/// Connect non-intrusively via SWD (`--gdb-bridge` or direct `probe-rs`) and print target boot status.
pub fn run_boot_status(
    chip: &str,
    elf_path: &Path,
    gdb_bridge: Option<&str>,
    speed: u32,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let xer_wire_addr = tool_common::find_symbol_address(elf_path, XER_WIRE_SYMBOL_NAME)
        .ok()
        .flatten();
    let rtt_symbol_addr = match tool_common::find_symbol_address(elf_path, "_SEGGER_RTT") {
        Ok(Some(addr)) => addr,
        _ => {
            return Err("Could not locate symbol address of _XER_WIRE or _SEGGER_RTT in ELF".into())
        }
    };
    let elf_data = std::fs::read(elf_path)?;
    let object_file = object::File::parse(&*elf_data).ok();

    let report = if let Some(host) = gdb_bridge {
        let addr = tool_common::normalize_rtt_bridge_addr(host);
        let mut client = GdbClient::connect(&addr)
            .map_err(|e| format!("Failed to connect to GDB bridge '{}': {}", addr, e))?;
        inspect_swd_boot_status(
            &mut client,
            chip,
            xer_wire_addr,
            rtt_symbol_addr,
            object_file.as_ref(),
        )
    } else {
        let lister = Lister::new();
        let probes = lister.list_all();
        let probe_info = probes
            .first()
            .ok_or_else(|| "No debug probes connected".to_string())?;
        let mut probe = probe_info
            .open()
            .map_err(|e| format!("Failed to open debug probe: {:?}", e))?;
        let _ = probe.set_speed(speed);
        let mut session = probe
            .attach(chip, probe_rs::Permissions::default())
            .map_err(|e| format!("Failed to attach probe to '{}': {:?}", chip, e))?;
        let core = session
            .core(0)
            .map_err(|e| format!("Failed to access Core 0: {:?}", e))?;
        let mut wrapper = ProbeRsCoreAccess::new(core);
        inspect_swd_boot_status(
            &mut wrapper,
            chip,
            xer_wire_addr,
            rtt_symbol_addr,
            object_file.as_ref(),
        )
    };

    if json {
        println!("{}", report.to_json());
    } else {
        println!("chip: {}", report.chip);
        println!("state: {}", report.state.as_str());
        println!("boot_ready: {}", report.boot_ready);
        println!("shell_idle: {}", report.shell_idle);
        println!("epoch: {}", report.epoch);
    }
    Ok(())
}

/// Dump raw `_XER_WIRE` and `_SEGGER_RTT` control blocks from target SRAM in hex + ASCII.
pub fn dump_xer_wire_memory<T: TargetAccess + ?Sized>(
    target: &mut T,
    xer_wire_addr: Option<u64>,
    rtt_symbol_addr: u64,
) -> Result<(), String> {
    if let Some(wire_addr) = xer_wire_addr {
        println!(
            "\n=== Dumping raw _XER_WIRE control block ({} bytes at 0x{:08X}) ===",
            XER_WIRE_TARGET_BYTES, wire_addr
        );
        let mut wire_mem = [0u8; XER_WIRE_TARGET_BYTES];
        target.read_mem(wire_addr, &mut wire_mem)?;
        print_hex_ascii_dump(wire_addr, &wire_mem);
    }
    println!(
        "\n=== Dumping wrapped _SEGGER_RTT control block (96 bytes at 0x{:08X}) ===",
        rtt_symbol_addr
    );
    let mut rtt_mem = [0u8; 96];
    target.read_mem(rtt_symbol_addr, &mut rtt_mem)?;
    print_hex_ascii_dump(rtt_symbol_addr, &rtt_mem);
    Ok(())
}

/// Format a 16-byte-per-row hexadecimal + printable ASCII memory dump to stdout.
pub fn print_hex_ascii_dump(start_addr: u64, data: &[u8]) {
    for (i, chunk) in data.chunks(16).enumerate() {
        let hex_string: Vec<String> = chunk.iter().map(|b| format!("{:02X}", b)).collect();
        let hex_part = hex_string.join(" ");
        let ascii_part: String = chunk
            .iter()
            .map(|&b| {
                if (32..=126).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        println!(
            "0x{:08X}: {:48} | {}",
            start_addr + (i * 16) as u64,
            hex_part,
            ascii_part
        );
    }
}
