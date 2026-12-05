//! Portable `no_std` COBS + CRC-16-CCITT packet multiplexer codec and runtime control messages.
//!
//! Shared across bare-metal Cortex-M firmware and host diagnostic tools (`tool_common`, `host_cli`)
//! so SWD (`_XER_WIRE` wrapping `_SEGGER_RTT`), high-speed UART, and BLE GATT transports speak
//! the exact same self-synchronizing wire framing.

use crate::status::TargetBootState;

/// Canonical stream identifier for `defmt` structured logs and deferred `cli_writeln!` frames.
pub const WIRE_STREAM_ID_DEFMT: u8 = 0;

/// Canonical stream identifier for interactive UTF-8 `cli` console I/O.
pub const WIRE_STREAM_ID_CLI: u8 = 1;

/// Reserved stream identifier used on in-band protocol control packets (`WIRE_FLAG_CONTROL`).
pub const WIRE_STREAM_ID_CONTROL: u8 = 0xFF;

/// Frame header flag indicating additional fragmented payload chunks follow (`1 << 0`).
pub const WIRE_FLAG_MORE: u8 = 1 << 0;

/// Frame header flag marking an in-band protocol control message (`1 << 7`).
pub const WIRE_FLAG_CONTROL: u8 = 1 << 7;

/// Byte width of the inner multiplex frame header (`[stream_id, flags, len_lo, len_hi]`).
pub const WIRE_FRAME_HEADER_LEN: usize = 4;

/// Byte width of the trailing little-endian `CRC-16-CCITT` checksum (`2` bytes).
pub const WIRE_FRAME_CRC_LEN: usize = 2;

/// Minimum runtime-negotiable frame payload MTU in bytes (`16` bytes).
pub const MIN_WIRE_MTU: u16 = 16;

/// Default initial frame payload MTU before runtime negotiation (`244` bytes, matching BLE 4.2/5.x DLE).
pub const DEFAULT_INITIAL_WIRE_MTU: u16 = 244;

/// Maximum single-frame payload capacity supported by static target SRAM buffers (`512` bytes).
pub const MAX_TARGET_WIRE_MTU: u16 = 512;

/// Maximum unencoded inner frame length (`header + MAX_TARGET_WIRE_MTU + crc16 = 518` bytes).
pub const MAX_TARGET_RAW_FRAME_LEN: usize =
    WIRE_FRAME_HEADER_LEN + (MAX_TARGET_WIRE_MTU as usize) + WIRE_FRAME_CRC_LEN;

/// Maximum COBS-encoded frame length including optional leading `0x00` sync and trailing `0x00` delimiter.
pub const MAX_TARGET_COBS_FRAME_LEN: usize = MAX_TARGET_RAW_FRAME_LEN + 6;

/// Control opcode byte for [`WireControlOp::StatusSnapshot`].
const CTRL_OP_STATUS_SNAPSHOT: u8 = 0x01;
/// Control opcode byte for [`WireControlOp::QueryStatus`].
const CTRL_OP_QUERY_STATUS: u8 = 0x02;
/// Control opcode byte for [`WireControlOp::NegotiateMtu`].
const CTRL_OP_NEGOTIATE_MTU: u8 = 0x03;
/// Control opcode byte for [`WireControlOp::MtuAck`].
const CTRL_OP_MTU_ACK: u8 = 0x04;
/// Control opcode byte for [`WireControlOp::Ping`].
const CTRL_OP_PING: u8 = 0x05;
/// Control opcode byte for [`WireControlOp::PingAck`].
const CTRL_OP_PING_ACK: u8 = 0x06;

/// Compact 16-entry nibble lookup table for `CRC-16-CCITT-FALSE` (`poly = 0x1021`, `init = 0xFFFF`).
const CRC16_NIBBLE_TABLE: [u16; 16] = [
    0x0000, 0x1021, 0x2042, 0x3063, 0x4084, 0x50A5, 0x60C6, 0x70E7, 0x8108, 0x9129, 0xA14A, 0xB16B,
    0xC18C, 0xD1AD, 0xE1CE, 0xF1EF,
];

/// Update a running `CRC-16-CCITT-FALSE` digest across `bytes`.
#[inline]
pub fn crc16_ccitt_update(mut crc: u16, bytes: &[u8]) -> u16 {
    for &b in bytes {
        let hi = ((crc >> 12) as u8) ^ (b >> 4);
        crc = CRC16_NIBBLE_TABLE[(hi & 0x0F) as usize] ^ (crc << 4);
        let lo = ((crc >> 12) as u8) ^ (b & 0x0F);
        crc = CRC16_NIBBLE_TABLE[(lo & 0x0F) as usize] ^ (crc << 4);
    }
    crc
}

/// Compute the 16-bit `CRC-16-CCITT-FALSE` (`init = 0xFFFF`) digest over `bytes`.
#[inline]
pub fn crc16_ccitt_fast(bytes: &[u8]) -> u16 {
    crc16_ccitt_update(0xFFFF, bytes)
}

/// Error conditions produced during wire frame encoding or decoding.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub enum WireCodecError {
    /// Output slice is too small to hold the COBS-framed packet.
    OutputBufferTooSmall,
    /// Payload exceeds the 16-bit frame length field (`> 65535` bytes).
    PayloadTooLarge,
    /// Incoming COBS block contained an invalid run-length offset or truncated run.
    InvalidCobsEncoding,
    /// Decoded frame is shorter than header + CRC-16 (`< 6` bytes) or length field mismatched.
    MalformedHeader,
    /// Computed `CRC-16-CCITT` did not match the trailing 2-byte frame checksum.
    CrcMismatch,
    /// Control packet payload contained an unknown opcode or truncated operands.
    InvalidControlMessage,
}

/// Decoded inner multiplex header (`[stream_id, flags, payload_len]`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub struct WireFrameHeader {
    /// Target logical stream identifier (`0` = `defmt`, `1` = `cli`, `0xFF` = `control`).
    pub stream_id: u8,
    /// Bitwise combination of `WIRE_FLAG_*` constants.
    pub flags: u8,
    /// Byte length of the payload slice inside this frame.
    pub payload_len: u16,
}

impl WireFrameHeader {
    /// Return `true` when [`WIRE_FLAG_CONTROL`] is set on this frame.
    #[inline]
    pub const fn is_control(&self) -> bool {
        (self.flags & WIRE_FLAG_CONTROL) != 0
    }

    /// Return `true` when [`WIRE_FLAG_MORE`] indicates further fragments follow.
    #[inline]
    pub const fn has_more_fragments(&self) -> bool {
        (self.flags & WIRE_FLAG_MORE) != 0
    }
}

/// In-band wire protocol control operations (`WIRE_FLAG_CONTROL`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub enum WireControlOp {
    /// Target lifecycle boot state and interactive shell idle epoch snapshot (`Target -> Host`).
    StatusSnapshot {
        /// Current firmware boot lifecycle state.
        boot_state: TargetBootState,
        /// `true` when the interactive CLI loop is parked waiting for input.
        shell_idle: bool,
        /// Wrapping 16-bit prompt idle epoch counter.
        epoch: u16,
    },
    /// Request an immediate [`Self::StatusSnapshot`] reply (`Host -> Target`).
    QueryStatus,
    /// Propose a new runtime maximum frame payload length in bytes (`Host -> Target`).
    NegotiateMtu {
        /// Requested maximum payload bytes per frame.
        max_payload_len: u16,
    },
    /// Confirm the active negotiated maximum frame payload length (`Target -> Host`).
    MtuAck {
        /// Clamped active maximum payload bytes per frame (`MIN_WIRE_MTU..=target_cap`).
        max_payload_len: u16,
    },
    /// Liveness echo request (`Host -> Target`).
    Ping {
        /// Caller-chosen sequence number echoed in [`Self::PingAck`].
        seq: u16,
    },
    /// Liveness echo response (`Target -> Host`).
    PingAck {
        /// Echoed sequence number from [`Self::Ping`].
        seq: u16,
    },
}

impl WireControlOp {
    /// Maximum encoded payload byte length of any [`WireControlOp`] (`4` bytes).
    pub const MAX_ENCODED_LEN: usize = 4;

    /// Serialize this control operation into `out` (`>= 4` bytes) and return the written length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, WireCodecError> {
        match *self {
            Self::StatusSnapshot {
                boot_state,
                shell_idle,
                epoch,
            } => {
                if out.len() < 4 {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                let status_byte = ((boot_state as u8) & 0x03) | if shell_idle { 0x04 } else { 0 };
                let ep = epoch.to_le_bytes();
                out[0] = CTRL_OP_STATUS_SNAPSHOT;
                out[1] = status_byte;
                out[2] = ep[0];
                out[3] = ep[1];
                Ok(4)
            }
            Self::QueryStatus => {
                if out.is_empty() {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                out[0] = CTRL_OP_QUERY_STATUS;
                Ok(1)
            }
            Self::NegotiateMtu { max_payload_len } => {
                if out.len() < 3 {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                let m = max_payload_len.to_le_bytes();
                out[0] = CTRL_OP_NEGOTIATE_MTU;
                out[1] = m[0];
                out[2] = m[1];
                Ok(3)
            }
            Self::MtuAck { max_payload_len } => {
                if out.len() < 3 {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                let m = max_payload_len.to_le_bytes();
                out[0] = CTRL_OP_MTU_ACK;
                out[1] = m[0];
                out[2] = m[1];
                Ok(3)
            }
            Self::Ping { seq } => {
                if out.len() < 3 {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                let s = seq.to_le_bytes();
                out[0] = CTRL_OP_PING;
                out[1] = s[0];
                out[2] = s[1];
                Ok(3)
            }
            Self::PingAck { seq } => {
                if out.len() < 3 {
                    return Err(WireCodecError::OutputBufferTooSmall);
                }
                let s = seq.to_le_bytes();
                out[0] = CTRL_OP_PING_ACK;
                out[1] = s[0];
                out[2] = s[1];
                Ok(3)
            }
        }
    }

    /// Decode a [`WireControlOp`] from a verified control frame payload slice.
    pub fn decode(payload: &[u8]) -> Result<Self, WireCodecError> {
        let Some(&op) = payload.first() else {
            return Err(WireCodecError::InvalidControlMessage);
        };
        match op {
            CTRL_OP_STATUS_SNAPSHOT => {
                if payload.len() < 4 {
                    return Err(WireCodecError::InvalidControlMessage);
                }
                let boot_state = TargetBootState::from_bits((payload[1] & 0x03) as u32);
                let shell_idle = (payload[1] & 0x04) != 0;
                let epoch = u16::from_le_bytes([payload[2], payload[3]]);
                Ok(Self::StatusSnapshot {
                    boot_state,
                    shell_idle,
                    epoch,
                })
            }
            CTRL_OP_QUERY_STATUS => Ok(Self::QueryStatus),
            CTRL_OP_NEGOTIATE_MTU => {
                if payload.len() < 3 {
                    return Err(WireCodecError::InvalidControlMessage);
                }
                Ok(Self::NegotiateMtu {
                    max_payload_len: u16::from_le_bytes([payload[1], payload[2]]),
                })
            }
            CTRL_OP_MTU_ACK => {
                if payload.len() < 3 {
                    return Err(WireCodecError::InvalidControlMessage);
                }
                Ok(Self::MtuAck {
                    max_payload_len: u16::from_le_bytes([payload[1], payload[2]]),
                })
            }
            CTRL_OP_PING => {
                if payload.len() < 3 {
                    return Err(WireCodecError::InvalidControlMessage);
                }
                Ok(Self::Ping {
                    seq: u16::from_le_bytes([payload[1], payload[2]]),
                })
            }
            CTRL_OP_PING_ACK => {
                if payload.len() < 3 {
                    return Err(WireCodecError::InvalidControlMessage);
                }
                Ok(Self::PingAck {
                    seq: u16::from_le_bytes([payload[1], payload[2]]),
                })
            }
            _ => Err(WireCodecError::InvalidControlMessage),
        }
    }
}

/// Encode `[stream_id, flags, len_lo, len_hi, payload..., crc_lo, crc_hi]` directly into `out`
/// using standard COBS framing (`0x00` delimiter) without an intermediate raw scratch buffer.
///
/// When `leading_sync_zero` is `true` (used on host-to-target frames), `out[0]` is `0x00` so the
/// target demultiplexer distinguishes framed wire packets from unframed interactive SEGGER RTT
/// terminal keystrokes when `deferred-strings` is disabled.
pub fn encode_wire_frame_cobs(
    stream_id: u8,
    flags: u8,
    payload: &[u8],
    leading_sync_zero: bool,
    out: &mut [u8],
) -> Result<usize, WireCodecError> {
    if payload.len() > u16::MAX as usize {
        return Err(WireCodecError::PayloadTooLarge);
    }
    let raw_len = WIRE_FRAME_HEADER_LEN + payload.len() + WIRE_FRAME_CRC_LEN;
    let max_cobs_overhead = (raw_len / 254) + 1;
    let min_needed = (if leading_sync_zero { 1 } else { 0 }) + raw_len + max_cobs_overhead + 1;
    if out.len() < min_needed {
        return Err(WireCodecError::OutputBufferTooSmall);
    }

    let len_le = (payload.len() as u16).to_le_bytes();
    let header_bytes = [stream_id, flags, len_le[0], len_le[1]];
    let mut crc = crc16_ccitt_update(0xFFFF, &header_bytes);
    crc = crc16_ccitt_update(crc, payload);
    let crc_le = crc.to_le_bytes();

    let mut write_idx = 0usize;
    if leading_sync_zero {
        out[0] = 0x00;
        write_idx = 1;
    }

    let mut code_idx = write_idx;
    write_idx += 1;
    let mut code: u8 = 1;

    let mut push_byte = |byte: u8, out_buf: &mut [u8]| {
        if byte == 0 {
            out_buf[code_idx] = code;
            code_idx = write_idx;
            write_idx += 1;
            code = 1;
        } else {
            out_buf[write_idx] = byte;
            write_idx += 1;
            code += 1;
            if code == 0xFF {
                out_buf[code_idx] = 0xFF;
                code_idx = write_idx;
                write_idx += 1;
                code = 1;
            }
        }
    };

    for &b in &header_bytes {
        push_byte(b, out);
    }
    for &b in payload {
        push_byte(b, out);
    }
    for &b in &crc_le {
        push_byte(b, out);
    }

    out[code_idx] = code;
    out[write_idx] = 0x00;
    write_idx += 1;
    Ok(write_idx)
}

/// Encode a [`WireControlOp`] into a COBS-framed packet in `out`.
pub fn encode_control_frame_cobs(
    op: &WireControlOp,
    leading_sync_zero: bool,
    out: &mut [u8],
) -> Result<usize, WireCodecError> {
    let mut payload = [0u8; WireControlOp::MAX_ENCODED_LEN];
    let len = op.encode(&mut payload)?;
    encode_wire_frame_cobs(
        WIRE_STREAM_ID_CONTROL,
        WIRE_FLAG_CONTROL,
        &payload[..len],
        leading_sync_zero,
        out,
    )
}

/// Decode a raw COBS block (excluding `0x00` delimiters) into `out` and verify its header & CRC-16.
pub fn decode_cobs_wire_frame<'a>(
    cobs_block: &[u8],
    out: &'a mut [u8],
) -> Result<(WireFrameHeader, &'a [u8]), WireCodecError> {
    if cobs_block.is_empty() {
        return Err(WireCodecError::MalformedHeader);
    }
    let mut read_idx = 0usize;
    let mut write_idx = 0usize;

    while read_idx < cobs_block.len() {
        let code = cobs_block[read_idx];
        if code == 0 {
            return Err(WireCodecError::InvalidCobsEncoding);
        }
        read_idx += 1;
        let copy_len = (code - 1) as usize;
        if read_idx + copy_len > cobs_block.len() {
            return Err(WireCodecError::InvalidCobsEncoding);
        }
        if write_idx + copy_len > out.len() {
            return Err(WireCodecError::OutputBufferTooSmall);
        }
        out[write_idx..write_idx + copy_len]
            .copy_from_slice(&cobs_block[read_idx..read_idx + copy_len]);
        read_idx += copy_len;
        write_idx += copy_len;

        if code < 0xFF && read_idx < cobs_block.len() {
            if write_idx >= out.len() {
                return Err(WireCodecError::OutputBufferTooSmall);
            }
            out[write_idx] = 0x00;
            write_idx += 1;
        }
    }

    if write_idx < WIRE_FRAME_HEADER_LEN + WIRE_FRAME_CRC_LEN {
        return Err(WireCodecError::MalformedHeader);
    }
    let stream_id = out[0];
    let flags = out[1];
    let payload_len = u16::from_le_bytes([out[2], out[3]]);
    let expected_total = WIRE_FRAME_HEADER_LEN + (payload_len as usize) + WIRE_FRAME_CRC_LEN;
    if write_idx != expected_total {
        return Err(WireCodecError::MalformedHeader);
    }

    let body_end = WIRE_FRAME_HEADER_LEN + (payload_len as usize);
    let expected_crc = u16::from_le_bytes([out[body_end], out[body_end + 1]]);
    let actual_crc = crc16_ccitt_fast(&out[..body_end]);
    if actual_crc != expected_crc {
        return Err(WireCodecError::CrcMismatch);
    }

    Ok((
        WireFrameHeader {
            stream_id,
            flags,
            payload_len,
        },
        &out[WIRE_FRAME_HEADER_LEN..body_end],
    ))
}

/// Output event yielded by [`WireFrameDecoder::push_byte`].
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
#[cfg_attr(all(target_arch = "arm", target_os = "none"), derive(defmt::Format))]
pub enum DecoderStep {
    /// More input bytes needed before a frame completes.
    NeedMoreBytes,
    /// A raw unframed CLI byte arrived while `allow_unframed_cli` fallback mode is active.
    RawUnframedCliByte(u8),
    /// A complete, CRC-verified wire frame is ready in `decoder_payload()`.
    FrameReady(WireFrameHeader),
    /// A corrupted or oversized COBS block was discarded at a `0x00` boundary.
    FrameDropped(WireCodecError),
}

/// Streaming byte-by-byte COBS + CRC-16 wire frame decoder with optional raw RTT CLI fallback.
pub struct WireFrameDecoder<const MAX_COBS: usize, const MAX_RAW: usize> {
    cobs_buf: [u8; MAX_COBS],
    cobs_len: usize,
    raw_buf: [u8; MAX_RAW],
    last_payload_end: usize,
    overflowed: bool,
    allow_unframed_cli: bool,
    in_framed_packet: bool,
    dropped_frames: u32,
}

impl<const MAX_COBS: usize, const MAX_RAW: usize> WireFrameDecoder<MAX_COBS, MAX_RAW> {
    /// Construct a new streaming [`WireFrameDecoder`].
    ///
    /// Set `allow_unframed_cli = true` on the target SWD down channel when `deferred-strings` is
    /// disabled so raw ASCII commands typed in a SEGGER RTT terminal pass directly to the CLI shell
    /// while `0x00`-delimited `host_cli` frames continue to decode as multiplexed packets.
    pub const fn new(allow_unframed_cli: bool) -> Self {
        Self {
            cobs_buf: [0u8; MAX_COBS],
            cobs_len: 0,
            raw_buf: [0u8; MAX_RAW],
            last_payload_end: WIRE_FRAME_HEADER_LEN,
            overflowed: false,
            allow_unframed_cli,
            in_framed_packet: false,
            dropped_frames: 0,
        }
    }

    /// Reset internal framing state.
    pub fn reset(&mut self) {
        self.cobs_len = 0;
        self.overflowed = false;
        self.in_framed_packet = false;
    }

    /// Return the total count of corrupted or oversized frames discarded since creation.
    pub const fn dropped_frames(&self) -> u32 {
        self.dropped_frames
    }

    /// Borrow the payload slice of the most recently yielded [`DecoderStep::FrameReady`].
    pub fn frame_payload(&self) -> &[u8] {
        &self.raw_buf[WIRE_FRAME_HEADER_LEN..self.last_payload_end]
    }

    /// Feed a single incoming byte into the decoder state machine.
    pub fn push_byte(&mut self, byte: u8) -> DecoderStep {
        if self.allow_unframed_cli && !self.in_framed_packet {
            if byte == 0x00 {
                self.in_framed_packet = true;
                self.cobs_len = 0;
                self.overflowed = false;
                return DecoderStep::NeedMoreBytes;
            }
            return DecoderStep::RawUnframedCliByte(byte);
        }

        if byte == 0x00 {
            self.in_framed_packet = false;
            if self.overflowed {
                self.cobs_len = 0;
                self.overflowed = false;
                self.dropped_frames = self.dropped_frames.wrapping_add(1);
                return DecoderStep::FrameDropped(WireCodecError::OutputBufferTooSmall);
            }
            if self.cobs_len == 0 {
                // Consecutive `0x00` sync delimiter (`... 0x00` end followed by `0x00 ...` start);
                // stay in framed packet mode when `allow_unframed_cli` is enabled!
                if self.allow_unframed_cli {
                    self.in_framed_packet = true;
                }
                return DecoderStep::NeedMoreBytes;
            }
            let block_len = self.cobs_len;
            self.cobs_len = 0;
            match decode_cobs_wire_frame(&self.cobs_buf[..block_len], &mut self.raw_buf) {
                Ok((hdr, _)) => {
                    self.last_payload_end = WIRE_FRAME_HEADER_LEN + (hdr.payload_len as usize);
                    DecoderStep::FrameReady(hdr)
                }
                Err(err) => {
                    self.dropped_frames = self.dropped_frames.wrapping_add(1);
                    DecoderStep::FrameDropped(err)
                }
            }
        } else {
            if self.cobs_len < MAX_COBS {
                self.cobs_buf[self.cobs_len] = byte;
                self.cobs_len += 1;
            } else {
                self.overflowed = true;
            }
            DecoderStep::NeedMoreBytes
        }
    }
}
