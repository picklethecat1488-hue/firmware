//! Isolated behavioral unit tests for the standalone `::wire` crate:
//! - Default zero-SRAM `DummyWireEndpoint` when RTT transport is disabled/unregistered
//! - COBS + `CRC-16-CCITT` framing across 254-byte run boundaries, CRC recovery & oversize drops
//! - `WireControlOp` round-trips & dynamic runtime `NegotiateMtu` fragmentation
//! - `WireEndpoint<true>` raw SEGGER RTT ASCII CLI fallback coexisting with `0x00`-framed packets
//! - Transport-gated `swd-rtt` SPSC `Channel` wrapping, blocking bounds, and non-tearing atomic enqueue

use std::collections::VecDeque;
use std::sync::Mutex;
use wire::{
    crc16_ccitt_fast, decode_cobs_wire_frame, dropped_up_frames, encode_control_frame_cobs,
    encode_wire_frame_cobs, flush_wire_up, is_dummy_backend_active, negotiated_mtu,
    poll_wire_control, read_wire_cli, reset_to_dummy_backend, set_boot_state, set_shell_idle,
    wire_has_pending_rx, write_wire_stream, DecoderStep, TargetBootState, WireByteLink,
    WireCodecError, WireControlOp, WireEndpoint, WireFrameDecoder, DEFAULT_INITIAL_WIRE_MTU,
    DUMMY_WIRE_ENDPOINT, MAX_TARGET_COBS_FRAME_LEN, MAX_TARGET_RAW_FRAME_LEN, MAX_TARGET_WIRE_MTU,
    MIN_WIRE_MTU, WIRE_FLAG_MORE, WIRE_STREAM_ID_CLI, WIRE_STREAM_ID_DEFMT,
};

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
fn test_default_dummy_wire_endpoint_zero_sram_and_noop_operations() {
    reset_to_dummy_backend();
    assert_eq!(core::mem::size_of_val(&DUMMY_WIRE_ENDPOINT), 0);
    assert!(is_dummy_backend_active());

    write_wire_stream(WIRE_STREAM_ID_DEFMT, b"dropped safely when RTT disabled");
    flush_wire_up();
    set_boot_state(TargetBootState::Booting);
    set_shell_idle(true);
    poll_wire_control();

    let mut rx_buf = [0u8; 16];
    assert!(!wire_has_pending_rx());
    assert_eq!(read_wire_cli(&mut rx_buf), 0);
    assert_eq!(negotiated_mtu(), DEFAULT_INITIAL_WIRE_MTU);
    assert_eq!(dropped_up_frames(), 0);
}

#[test]
fn test_crc16_ccitt_and_cobs_frame_round_trips_across_254_byte_blocks() {
    assert_eq!(crc16_ccitt_fast(b"123456789"), 0x29B1);

    let payloads: &[&[u8]] = &[
        b"",
        b"\x00",
        b"\x00\x00\x00",
        b"xerxes wire protocol",
        &[0x11, 0x00, 0x22, 0x00, 0x33, 0x44],
        &[0xAB; 300],
    ];

    for &input in payloads {
        let mut encoded = [0u8; MAX_TARGET_COBS_FRAME_LEN];
        let enc_len = encode_wire_frame_cobs(WIRE_STREAM_ID_DEFMT, 0, input, false, &mut encoded)
            .expect("encode cobs frame");
        assert_eq!(encoded[enc_len - 1], 0x00);
        assert!(!encoded[..enc_len - 1].contains(&0x00));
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
fn test_wire_endpoint_strict_mode_dynamic_mtu_fragmentation_and_drop_counting() {
    let endpoint = WireEndpoint::<false>::new();
    assert_eq!(endpoint.negotiated_mtu(), DEFAULT_INITIAL_WIRE_MTU);
    let link = MockWireLink::new(8192);

    link.push_rx(b"unframed\n");
    let mut out = [0u8; 32];
    assert_eq!(
        endpoint.read_cli(&link, &mut out, || (TargetBootState::Ready, true, 1)),
        0
    );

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

    assert_eq!(endpoint.set_negotiated_mtu(4096), MAX_TARGET_WIRE_MTU);

    let tiny_link = MockWireLink::new(10);
    endpoint.send_stream(&tiny_link, WIRE_STREAM_ID_CLI, b"payload exceeding 10B cap");
    assert_eq!(endpoint.dropped_up_frames(), 1);
    assert!(tiny_link.take_tx().is_empty());
}

#[cfg(feature = "swd-rtt")]
mod swd_rtt_tests {
    use core::sync::atomic::{AtomicU16, AtomicU32, AtomicUsize, Ordering};
    use wire::rtt::{
        Channel, RttHeader, SwdRttWireBackend, XerWireControlBlock, MODE_BLOCK_IF_FULL,
        MODE_NON_BLOCKING_TRIM,
    };
    use wire::{
        is_dummy_backend_active, register_wire_backend, reset_to_dummy_backend, set_boot_state,
        write_wire_stream, TargetBootState, WIRE_STREAM_ID_CLI, XER_WIRE_HEADER_VERSION,
        XER_WIRE_MAGIC,
    };

    #[test]
    fn test_rtt_channel_wrapping_blocking_and_atomic_frame_writes() {
        let mut buf = [0u8; 16];
        let chan = Channel {
            name: core::ptr::null(),
            buffer: buf.as_mut_ptr(),
            size: 16,
            write: AtomicUsize::new(14),
            read: AtomicUsize::new(0),
            flags: AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
        };
        chan.write_all(&[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(chan.write.load(Ordering::Relaxed), 2);
        assert_eq!(buf[14], 0xAA);
        assert_eq!(buf[15], 0xBB);
        assert_eq!(buf[0], 0xCC);
        assert_eq!(buf[1], 0xDD);

        let mut block_buf = [0u8; 16];
        let block_chan = Channel {
            name: core::ptr::null(),
            buffer: block_buf.as_mut_ptr(),
            size: 16,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            flags: AtomicUsize::new(MODE_BLOCK_IF_FULL),
        };
        assert_eq!(block_chan.blocking_write(&[0x11; 15]), 15);
        assert_eq!(block_chan.blocking_write(&[0x22; 5]), 0);

        let mut atomic_backing = [0u8; 32];
        let atomic_chan = Channel {
            name: c"Terminal".as_ptr().cast(),
            buffer: atomic_backing.as_mut_ptr(),
            size: atomic_backing.len(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            flags: AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
        };
        assert!(atomic_chan.try_write_frame_atomic(&[0xAA; 20]));
        assert!(!atomic_chan.try_write_frame_atomic(&[0xBB; 15]));
        assert_eq!(atomic_chan.write.load(Ordering::Acquire), 20);
        atomic_chan.read.store(16, Ordering::Release);
        let wrap_frame: Vec<u8> = (1u8..=20u8).collect();
        assert!(atomic_chan.try_write_frame_atomic(&wrap_frame));
        assert_eq!(atomic_chan.write.load(Ordering::Acquire), (20 + 20) % 32);
    }

    #[test]
    fn test_registering_swd_rtt_backend_replaces_dummy_and_restores_cleanly() {
        let up_buf = Box::leak(Box::new([0u8; 256]));
        let down_buf = Box::leak(Box::new([0u8; 64]));
        let rtt_hdr = Box::leak(Box::new(RttHeader {
            id: *b"SEGGER RTT\0\0\0\0\0\0",
            max_up_channels: 1,
            max_down_channels: 1,
            up_channels: [Channel {
                name: c"Terminal".as_ptr().cast(),
                buffer: up_buf.as_mut_ptr(),
                size: up_buf.len(),
                write: AtomicUsize::new(0),
                read: AtomicUsize::new(0),
                flags: AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
            }],
            down_channels: [Channel {
                name: c"Terminal".as_ptr().cast(),
                buffer: down_buf.as_mut_ptr(),
                size: down_buf.len(),
                write: AtomicUsize::new(0),
                read: AtomicUsize::new(0),
                flags: AtomicUsize::new(MODE_NON_BLOCKING_TRIM),
            }],
        }));
        let rtt_ptr: *mut RttHeader = rtt_hdr;
        let wire_blk = Box::leak(Box::new(XerWireControlBlock {
            magic: XER_WIRE_MAGIC,
            header_version: XER_WIRE_HEADER_VERSION,
            negotiated_mtu: AtomicU16::new(244),
            dropped_up_frames: AtomicU32::new(0),
            rtt_header: rtt_ptr,
            up_channel: unsafe { core::ptr::addr_of_mut!((*rtt_ptr).up_channels[0]) },
            down_channel: unsafe { core::ptr::addr_of_mut!((*rtt_ptr).down_channels[0]) },
        }));
        let backend: &'static SwdRttWireBackend<false> =
            Box::leak(Box::new(SwdRttWireBackend::new(wire_blk)));

        register_wire_backend(backend);
        assert!(!is_dummy_backend_active());
        set_boot_state(TargetBootState::Ready);
        write_wire_stream(WIRE_STREAM_ID_CLI, b"hello");
        assert!(rtt_hdr.up_channels[0].has_data());

        reset_to_dummy_backend();
        assert!(is_dummy_backend_active());
    }
}
