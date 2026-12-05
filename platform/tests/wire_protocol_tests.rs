//! Isolated behavioral unit tests for `platform::wire` COBS+CRC16 framing, control messages,
//! dynamic MTU segmentation, raw SEGGER RTT fallback (`ALLOW_RAW_CLI_FALLBACK`), and atomic ring enqueue.

use core::sync::atomic::{AtomicUsize, Ordering};
use platform::defmt_logger::Channel;
use platform::rtt::TargetBootState;
use platform::wire::{
    crc16_ccitt_fast, decode_cobs_wire_frame, encode_control_frame_cobs, encode_wire_frame_cobs,
    DecoderStep, WireByteLink, WireCodecError, WireControlOp, WireEndpoint, WireFrameDecoder,
    DEFAULT_INITIAL_WIRE_MTU, MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN,
    MAX_TARGET_WIRE_MTU, MIN_WIRE_MTU, WIRE_FLAG_MORE, WIRE_STREAM_ID_CLI, WIRE_STREAM_ID_DEFMT,
};
use std::collections::VecDeque;
use std::sync::Mutex;

/// Mock [`WireByteLink`] backed by in-memory TX/RX byte queues with configurable TX capacity.
struct MockWireLink {
    tx_bytes: Mutex<Vec<u8>>,
    rx_bytes: Mutex<VecDeque<u8>>,
    max_tx_capacity: usize,
}

impl MockWireLink {
    fn new(max_tx_capacity: usize) -> Self {
        Self {
            tx_bytes: Mutex::new(Vec::new()),
            rx_bytes: Mutex::new(VecDeque::new()),
            max_tx_capacity,
        }
    }

    fn push_rx(&self, data: &[u8]) {
        let mut guard = self.rx_bytes.lock().unwrap();
        guard.extend(data.iter().copied());
    }

    fn take_tx(&self) -> Vec<u8> {
        let mut guard = self.tx_bytes.lock().unwrap();
        std::mem::take(&mut *guard)
    }
}

impl WireByteLink for MockWireLink {
    fn write_frame_atomic(&self, framed_bytes: &[u8]) -> bool {
        let mut guard = self.tx_bytes.lock().unwrap();
        if guard.len() + framed_bytes.len() > self.max_tx_capacity {
            return false;
        }
        guard.extend_from_slice(framed_bytes);
        true
    }

    fn read_rx_bytes(&self, out: &mut [u8]) -> usize {
        let mut guard = self.rx_bytes.lock().unwrap();
        let mut count = 0usize;
        for slot in out.iter_mut() {
            let Some(b) = guard.pop_front() else {
                break;
            };
            *slot = b;
            count += 1;
        }
        count
    }

    fn has_pending_rx(&self) -> bool {
        !self.rx_bytes.lock().unwrap().is_empty()
    }
}

#[test]
fn test_crc16_ccitt_and_cobs_frame_round_trips_across_254_byte_blocks() {
    // Standard CRC-16-CCITT-FALSE check value for ASCII "123456789" is 0x29B1.
    assert_eq!(crc16_ccitt_fast(b"123456789"), 0x29B1);

    let payloads: &[&[u8]] = &[
        b"",
        b"\x00",
        b"\x00\x00\x00",
        b"xerxes wire protocol",
        &[0x11, 0x00, 0x22, 0x00, 0x33, 0x44],
        &[0xAB; 300], // crosses the 254-byte non-zero COBS run block boundary
    ];

    for &input in payloads {
        let mut encoded = [0u8; MAX_TARGET_COBS_FRAME_LEN];
        let enc_len = encode_wire_frame_cobs(WIRE_STREAM_ID_DEFMT, 0, input, false, &mut encoded)
            .expect("encode cobs frame");
        assert_eq!(encoded[enc_len - 1], 0x00);
        assert!(
            !encoded[..enc_len - 1].contains(&0x00),
            "COBS frame interior must never contain 0x00"
        );
        let mut raw = [0u8; MAX_TARGET_RAW_FRAME_LEN];
        let (hdr, dec_payload) =
            decode_cobs_wire_frame(&encoded[..enc_len - 1], &mut raw).expect("decode cobs frame");
        assert_eq!(hdr.stream_id, WIRE_STREAM_ID_DEFMT);
        assert!(!hdr.has_more_fragments());
        assert_eq!(dec_payload, input);
    }
}

#[test]
fn test_wire_frame_crc_recovery_and_oversize_drop() {
    let payload = [0x00, 0x01, 0x00, 0xFE, 0x00, 0x55, 0xAA];
    let mut cobs_buf = [0u8; MAX_TARGET_COBS_FRAME_LEN];
    let n = encode_wire_frame_cobs(
        WIRE_STREAM_ID_DEFMT,
        WIRE_FLAG_MORE,
        &payload,
        false,
        &mut cobs_buf,
    )
    .expect("encode frame");

    let mut raw_buf = [0u8; MAX_TARGET_RAW_FRAME_LEN];
    let (hdr, dec_payload) =
        decode_cobs_wire_frame(&cobs_buf[..n - 1], &mut raw_buf).expect("decode frame");
    assert_eq!(hdr.stream_id, WIRE_STREAM_ID_DEFMT);
    assert_eq!(hdr.flags, WIRE_FLAG_MORE);
    assert!(hdr.has_more_fragments());
    assert!(!hdr.is_control());
    assert_eq!(dec_payload, &payload[..]);

    // Streaming decoder recovers cleanly after a corrupted frame and after an oversized frame.
    let mut corrupted = cobs_buf[..n].to_vec();
    corrupted[2] ^= 0xFF;

    let mut valid_cli = [0u8; 128];
    let valid_n =
        encode_wire_frame_cobs(WIRE_STREAM_ID_CLI, 0, b"status\r\n", false, &mut valid_cli)
            .expect("encode cli");

    let mut dec = WireFrameDecoder::<32, 24>::new(false);
    let mut drop_errors = 0usize;
    for &b in &corrupted {
        if let DecoderStep::FrameDropped(err) = dec.push_byte(b) {
            if matches!(
                err,
                WireCodecError::CrcMismatch
                    | WireCodecError::InvalidCobsEncoding
                    | WireCodecError::MalformedHeader
            ) {
                drop_errors += 1;
            }
        }
    }
    assert_eq!(drop_errors, 1);
    assert_eq!(dec.dropped_frames(), 1);

    // Push >32 non-zero bytes followed by 0x00 to trigger OutputBufferTooSmall drop, then verify valid_cli decodes.
    for _ in 0..40 {
        let _ = dec.push_byte(0x42);
    }
    assert_eq!(
        dec.push_byte(0x00),
        DecoderStep::FrameDropped(WireCodecError::OutputBufferTooSmall)
    );
    assert_eq!(dec.dropped_frames(), 2);

    let mut recovered_payload = Vec::new();
    for &b in &valid_cli[..valid_n] {
        if let DecoderStep::FrameReady(h) = dec.push_byte(b) {
            assert_eq!(h.stream_id, WIRE_STREAM_ID_CLI);
            recovered_payload.extend_from_slice(dec.frame_payload());
        }
    }
    assert_eq!(recovered_payload, b"status\r\n");
}

#[test]
fn test_wire_control_op_round_trips_and_validation() {
    let ops = [
        WireControlOp::StatusSnapshot {
            boot_state: TargetBootState::Reset,
            shell_idle: false,
            epoch: 0,
        },
        WireControlOp::StatusSnapshot {
            boot_state: TargetBootState::Booting,
            shell_idle: false,
            epoch: 3,
        },
        WireControlOp::StatusSnapshot {
            boot_state: TargetBootState::Ready,
            shell_idle: true,
            epoch: 0xBEEF,
        },
        WireControlOp::StatusSnapshot {
            boot_state: TargetBootState::Faulted,
            shell_idle: false,
            epoch: 42,
        },
        WireControlOp::QueryStatus,
        WireControlOp::NegotiateMtu {
            max_payload_len: 512,
        },
        WireControlOp::MtuAck {
            max_payload_len: 244,
        },
        WireControlOp::Ping { seq: 0x5678 },
        WireControlOp::PingAck { seq: 0x5678 },
    ];

    for op in ops {
        let mut framed = [0u8; 32];
        let n = encode_control_frame_cobs(&op, true, &mut framed).expect("encode control");
        assert_eq!(framed[0], 0x00);
        assert_eq!(framed[n - 1], 0x00);

        let mut raw = [0u8; 32];
        let (hdr, payload) =
            decode_cobs_wire_frame(&framed[1..n - 1], &mut raw).expect("decode control");
        assert!(hdr.is_control());
        let decoded = WireControlOp::decode(payload).expect("decode control payload");
        assert_eq!(decoded, op);
    }

    assert_eq!(
        WireControlOp::decode(&[]),
        Err(WireCodecError::InvalidControlMessage)
    );
    assert_eq!(
        WireControlOp::decode(&[0xFE, 0x00]),
        Err(WireCodecError::InvalidControlMessage)
    );
}

#[test]
fn test_wire_endpoint_raw_rtt_fallback_coexists_with_framed_host_cli_packets() {
    // Simulates `deferred-strings` disabled (`ALLOW_RAW_CLI_FALLBACK = true`):
    // 1. An external SEGGER RTT viewer sends unframed ASCII `"help\r\n"` on Channel 0 Down.
    // 2. `host_cli` sends `0x00`-prefixed COBS+CRC16 `cli` and `NegotiateMtu` packets on the same pipe.
    let endpoint = WireEndpoint::<true>::new();
    let link = MockWireLink::new(4096);

    link.push_rx(b"help\r\n");
    let mut cli_out = [0u8; 32];
    let n_raw = endpoint.read_cli(&link, &mut cli_out, || (TargetBootState::Ready, true, 7));
    assert_eq!(&cli_out[..n_raw], b"help\r\n");

    let mut mtu_req = [0u8; 32];
    let mtu_n = encode_control_frame_cobs(
        &WireControlOp::NegotiateMtu {
            max_payload_len: 380,
        },
        true,
        &mut mtu_req,
    )
    .unwrap();
    let mut framed_cmd = [0u8; 64];
    let cmd_n =
        encode_wire_frame_cobs(WIRE_STREAM_ID_CLI, 0, b"ver\n", true, &mut framed_cmd).unwrap();

    link.push_rx(&mtu_req[..mtu_n]);
    link.push_rx(&framed_cmd[..cmd_n]);
    link.push_rx(b"stat\n");

    let mut combined_cli = Vec::new();
    loop {
        let n = endpoint.read_cli(&link, &mut cli_out, || (TargetBootState::Ready, true, 8));
        if n == 0 {
            break;
        }
        combined_cli.extend_from_slice(&cli_out[..n]);
    }

    assert_eq!(endpoint.negotiated_mtu(), 380);
    assert_eq!(combined_cli, b"ver\nstat\n");

    // Verify target emitted `MtuAck(380)` on the Up pipe.
    let tx = link.take_tx();
    let mut dec = WireFrameDecoder::<64, 48>::new(false);
    let mut acks = Vec::new();
    for b in tx {
        if let DecoderStep::FrameReady(hdr) = dec.push_byte(b) {
            if hdr.is_control() {
                acks.push(WireControlOp::decode(dec.frame_payload()).unwrap());
            }
        }
    }
    assert_eq!(
        acks,
        vec![WireControlOp::MtuAck {
            max_payload_len: 380
        }]
    );
}

#[test]
fn test_wire_endpoint_strict_mode_dynamic_mtu_fragmentation_and_control_ops() {
    let endpoint = WireEndpoint::<false>::new();
    assert_eq!(endpoint.negotiated_mtu(), DEFAULT_INITIAL_WIRE_MTU);
    let link = MockWireLink::new(8192);

    // Unframed ASCII without leading 0x00 in strict mode must NOT leak into CLI RX.
    link.push_rx(b"unframed\n");
    let mut out = [0u8; 32];
    assert_eq!(
        endpoint.read_cli(&link, &mut out, || (TargetBootState::Ready, true, 1)),
        0
    );

    // Clamp MTU below MIN_WIRE_MTU -> MIN_WIRE_MTU (16 B), then send a 40-byte payload (3 fragments: 16 + 16 + 8).
    let mut neg_min = [0u8; 32];
    let n_neg = encode_control_frame_cobs(
        &WireControlOp::NegotiateMtu { max_payload_len: 4 },
        true,
        &mut neg_min,
    )
    .unwrap();
    let mut query = [0u8; 32];
    let n_q = encode_control_frame_cobs(&WireControlOp::QueryStatus, true, &mut query).unwrap();
    let mut ping = [0u8; 32];
    let n_p = encode_control_frame_cobs(&WireControlOp::Ping { seq: 99 }, true, &mut ping).unwrap();

    link.push_rx(&neg_min[..n_neg]);
    link.push_rx(&query[..n_q]);
    link.push_rx(&ping[..n_p]);
    endpoint.poll_rx(&link, || (TargetBootState::Ready, true, 12));

    assert_eq!(endpoint.negotiated_mtu(), MIN_WIRE_MTU);
    let _ = link.take_tx();

    let payload: Vec<u8> = (0u8..40u8).collect();
    endpoint.send_stream(&link, WIRE_STREAM_ID_DEFMT, &payload);

    let tx = link.take_tx();
    let mut dec =
        WireFrameDecoder::<MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN>::new(false);
    let mut chunks = Vec::new();
    for b in tx {
        if let DecoderStep::FrameReady(hdr) = dec.push_byte(b) {
            assert_eq!(hdr.stream_id, WIRE_STREAM_ID_DEFMT);
            chunks.push((hdr.has_more_fragments(), dec.frame_payload().to_vec()));
        }
    }
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0], (true, (0u8..16u8).collect::<Vec<u8>>()));
    assert_eq!(chunks[1], (true, (16u8..32u8).collect::<Vec<u8>>()));
    assert_eq!(chunks[2], (false, (32u8..40u8).collect::<Vec<u8>>()));

    // Clamp above MAX_TARGET_WIRE_MTU -> MAX_TARGET_WIRE_MTU (512 B).
    assert_eq!(endpoint.set_negotiated_mtu(4096), MAX_TARGET_WIRE_MTU);
}

#[test]
fn test_rtt_channel_try_write_frame_atomic_never_tears_frames() {
    let mut backing = [0u8; 32];
    let channel = Channel {
        name: c"Terminal".as_ptr().cast(),
        buffer: backing.as_mut_ptr(),
        size: backing.len(),
        write: AtomicUsize::new(0),
        read: AtomicUsize::new(0),
        flags: AtomicUsize::new(0),
    };

    // Capacity of a 32-byte SPSC ring with 1 sentinel slot is 31 bytes.
    assert!(channel.try_write_frame_atomic(&[0xAA; 20]));
    assert_eq!(channel.write.load(Ordering::Acquire), 20);

    // 15-byte frame exceeds remaining 11 bytes: must return false and write ZERO bytes!
    assert!(!channel.try_write_frame_atomic(&[0xBB; 15]));
    assert_eq!(channel.write.load(Ordering::Acquire), 20);

    // Advance consumer read pointer to 16 -> free space becomes (31 - 4) = 27 bytes across wrap-around.
    channel.read.store(16, Ordering::Release);
    let wrap_frame: Vec<u8> = (1u8..=20u8).collect();
    assert!(channel.try_write_frame_atomic(&wrap_frame));
    let w = channel.write.load(Ordering::Acquire);
    assert_eq!(w, (20 + 20) % 32);

    // Verify WireEndpoint increments dropped_up_frames when link rejects an atomic frame.
    let endpoint = WireEndpoint::<false>::new();
    let tiny_link = MockWireLink::new(10);
    endpoint.send_stream(&tiny_link, WIRE_STREAM_ID_CLI, b"payload exceeding 10B cap");
    assert_eq!(endpoint.dropped_up_frames(), 1);
    assert!(tiny_link.take_tx().is_empty());
}
