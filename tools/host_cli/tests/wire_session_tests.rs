//! End-to-end behavioral integration tests for `host_cli::session::HostWireSession`,
//! modular `WireSessionOptions`, `SwdWireChannelPair` (`_XER_WIRE` wrapping `_SEGGER_RTT`),
//! `BytePipeWireTransport` (UART/BLE), and metadata-driven stream & transport validation.

use ::wire::{
    encode_rtt_status_flags, encode_wire_frame_cobs, TargetBootState, WireByteLink, WireControlOp,
    WireEndpoint, DEFAULT_INITIAL_WIRE_MTU, WIRE_FLAG_MORE, WIRE_STREAM_ID_CLI,
    WIRE_STREAM_ID_DEFMT, XER_WIRE_HEADER_VERSION, XER_WIRE_MAGIC,
};
use host_cli::{
    inspect_swd_boot_status, parse_xer_wire_block, run_wire_session, BleTransportConfig,
    BleWireTransport, BytePipeWireTransport, DemuxedWireItem, HostCliEvent, HostWireSession,
    StreamSelection, SwdWireChannelPair, TargetAccess, TransportSelection, UartTransportConfig,
    UartWireTransport, WireAttachBehavior, WireEndpointConfig, WireHostTransport, WireOutputConfig,
    WireSessionOptions, WireTargetMetadata, DEFAULT_WIRE_UART_BAUD,
};
use platform::types::{WireStreamDirection, WireStreamEncoding, WireTransportKind};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use tool_common::{ProjectInfo, StreamInfo};

/// Base SRAM address of our simulated target memory window.
const MOCK_SRAM_BASE: u64 = 0x2000_0000;
/// Address of `_XER_WIRE` (`32` bytes) inside simulated SRAM.
const MOCK_XER_WIRE_ADDR: u64 = MOCK_SRAM_BASE + 0x0040;
/// Address of `_SEGGER_RTT` (`72` bytes: header + 1 Up + 1 Down) inside simulated SRAM.
const MOCK_RTT_ADDR: u64 = MOCK_SRAM_BASE + 0x0100;
/// Address of `"Terminal\0"` C-string inside simulated SRAM.
const MOCK_NAME_ADDR: u64 = MOCK_SRAM_BASE + 0x0180;
/// Address of Up Channel 0 ring buffer (`1024` bytes) inside simulated SRAM.
const MOCK_UP_BUF_ADDR: u64 = MOCK_SRAM_BASE + 0x0200;
const MOCK_UP_BUF_SIZE: u32 = 1024;
/// Address of Down Channel 0 ring buffer (`256` bytes) inside simulated SRAM.
const MOCK_DOWN_BUF_ADDR: u64 = MOCK_SRAM_BASE + 0x0600;
const MOCK_DOWN_BUF_SIZE: u32 = 256;

/// Contiguous byte-addressable mock target SRAM implementing [`TargetAccess`].
struct MockSramTarget {
    mem: Vec<u8>,
}

impl MockSramTarget {
    fn new_with_xer_wire() -> Self {
        let mut sram = Self {
            mem: vec![0u8; 0x1000],
        };
        sram.write_mem(MOCK_NAME_ADDR, b"Terminal\0").unwrap();

        // Populate `_SEGGER_RTT` header (`16`-byte magic + max_up=1 + max_down=1).
        let mut rtt_hdr = [0u8; 24];
        rtt_hdr[0..10].copy_from_slice(b"SEGGER RTT");
        rtt_hdr[16..20].copy_from_slice(&1u32.to_le_bytes());
        rtt_hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        sram.write_mem(MOCK_RTT_ADDR, &rtt_hdr).unwrap();

        // Up Channel 0 at `MOCK_RTT_ADDR + 24`.
        sram.write_u32(MOCK_RTT_ADDR + 24, MOCK_NAME_ADDR as u32);
        sram.write_u32(MOCK_RTT_ADDR + 28, MOCK_UP_BUF_ADDR as u32);
        sram.write_u32(MOCK_RTT_ADDR + 32, MOCK_UP_BUF_SIZE);
        sram.write_u32(MOCK_RTT_ADDR + 36, 0); // write
        sram.write_u32(MOCK_RTT_ADDR + 40, 0); // read
        sram.write_u32(MOCK_RTT_ADDR + 44, 0); // flags

        // Down Channel 0 at `MOCK_RTT_ADDR + 48`.
        let init_down_flags = encode_rtt_status_flags(0, TargetBootState::Booting, false, 0);
        sram.write_u32(MOCK_RTT_ADDR + 48, MOCK_NAME_ADDR as u32);
        sram.write_u32(MOCK_RTT_ADDR + 52, MOCK_DOWN_BUF_ADDR as u32);
        sram.write_u32(MOCK_RTT_ADDR + 56, MOCK_DOWN_BUF_SIZE);
        sram.write_u32(MOCK_RTT_ADDR + 60, 0); // write
        sram.write_u32(MOCK_RTT_ADDR + 64, 0); // read
        sram.write_u32(MOCK_RTT_ADDR + 68, init_down_flags);

        // Populate `_XER_WIRE` (`32` bytes).
        let mut wire_blk = [0u8; 32];
        wire_blk[0..12].copy_from_slice(&XER_WIRE_MAGIC);
        wire_blk[12..14].copy_from_slice(&XER_WIRE_HEADER_VERSION.to_le_bytes());
        wire_blk[14..16].copy_from_slice(&DEFAULT_INITIAL_WIRE_MTU.to_le_bytes());
        wire_blk[16..20].copy_from_slice(&0u32.to_le_bytes());
        wire_blk[20..24].copy_from_slice(&(MOCK_RTT_ADDR as u32).to_le_bytes());
        wire_blk[24..28].copy_from_slice(&((MOCK_RTT_ADDR + 24) as u32).to_le_bytes());
        wire_blk[28..32].copy_from_slice(&((MOCK_RTT_ADDR + 48) as u32).to_le_bytes());
        sram.write_mem(MOCK_XER_WIRE_ADDR, &wire_blk).unwrap();

        sram
    }

    fn write_u32(&mut self, addr: u64, val: u32) {
        self.write_mem(addr, &val.to_le_bytes()).unwrap();
    }

    fn read_u32(&mut self, addr: u64) -> u32 {
        let mut b = [0u8; 4];
        self.read_mem(addr, &mut b).unwrap();
        u32::from_le_bytes(b)
    }

    /// Simulate target firmware pushing COBS-framed bytes into `_SEGGER_RTT.up_channels[0]`.
    fn target_push_up(&mut self, bytes: &[u8]) {
        let mut w = self.read_u32(MOCK_RTT_ADDR + 36) as usize;
        let size = MOCK_UP_BUF_SIZE as usize;
        for &b in bytes {
            self.write_mem(MOCK_UP_BUF_ADDR + w as u64, &[b]).unwrap();
            w = (w + 1) % size;
        }
        self.write_u32(MOCK_RTT_ADDR + 36, w as u32);
    }

    /// Simulate target firmware draining all pending bytes from `_SEGGER_RTT.down_channels[0]`.
    fn target_drain_down(&mut self) -> Vec<u8> {
        let w = self.read_u32(MOCK_RTT_ADDR + 60) as usize;
        let mut r = self.read_u32(MOCK_RTT_ADDR + 64) as usize;
        let size = MOCK_DOWN_BUF_SIZE as usize;
        let mut out = Vec::new();
        while r != w {
            let mut b = [0u8; 1];
            self.read_mem(MOCK_DOWN_BUF_ADDR + r as u64, &mut b)
                .unwrap();
            out.push(b[0]);
            r = (r + 1) % size;
        }
        self.write_u32(MOCK_RTT_ADDR + 64, r as u32);
        out
    }

    fn target_set_down_status(&mut self, state: TargetBootState, idle: bool, epoch: u16) {
        let flags = encode_rtt_status_flags(0, state, idle, epoch);
        self.write_u32(MOCK_RTT_ADDR + 68, flags);
    }
}

impl TargetAccess for MockSramTarget {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let start =
            addr.checked_sub(MOCK_SRAM_BASE)
                .ok_or_else(|| "Address below MOCK_SRAM_BASE".to_string())? as usize;
        let end = start + buf.len();
        if end > self.mem.len() {
            return Err("MockSramTarget read out of bounds".to_string());
        }
        buf.copy_from_slice(&self.mem[start..end]);
        Ok(())
    }

    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), String> {
        let start =
            addr.checked_sub(MOCK_SRAM_BASE)
                .ok_or_else(|| "Address below MOCK_SRAM_BASE".to_string())? as usize;
        let end = start + buf.len();
        if end > self.mem.len() {
            return Err("MockSramTarget write out of bounds".to_string());
        }
        self.mem[start..end].copy_from_slice(buf);
        Ok(())
    }
}

fn sample_project_info(
    chip: &str,
    board: &str,
    bin_name: &str,
    streams: Vec<StreamInfo>,
) -> ProjectInfo {
    ProjectInfo {
        chip: chip.to_string(),
        board_type: board.to_string(),
        bin_name: Some(bin_name.to_string()),
        release_build: Some(false),
        trace_mode: Some("none".to_string()),
        flash_write_size: 256,
        flash_erase_size: 4096,
        stack_scan_limit: 512,
        flash_start: 0x1000_0000,
        partitions: Vec::new(),
        streams,
        checksum: 0x1234,
        elf_meta_crc16: 0x5678,
        board_crc16: 0x9ABC,
        program_metadata_addr: 0x1000_0100,
        program_metadata_size: 11,
    }
}

#[test]
fn test_swd_wire_channel_pair_and_host_wire_session_demux_fragmentation_and_idle_gating() {
    let mut sram = MockSramTarget::new_with_xer_wire();

    let boot_initial = inspect_swd_boot_status(
        &mut sram,
        "rp2040",
        Some(MOCK_XER_WIRE_ADDR),
        MOCK_RTT_ADDR,
        None,
    );
    assert_eq!(boot_initial.state, TargetBootState::Booting);
    assert!(!boot_initial.boot_ready);
    assert!(!boot_initial.shell_idle);

    let parsed =
        parse_xer_wire_block(&mut sram, MOCK_XER_WIRE_ADDR, None).expect("parse _XER_WIRE");
    assert_eq!(parsed.header_version, XER_WIRE_HEADER_VERSION);
    assert_eq!(parsed.negotiated_mtu, DEFAULT_INITIAL_WIRE_MTU);
    assert_eq!(parsed.up_channel.name(), Some("Terminal"));
    assert_eq!(parsed.down_channel.name(), Some("Terminal"));

    let mut swd = SwdWireChannelPair::new(sram, parsed);
    swd.enable_blocking_up_mode()
        .expect("enable blocking up mode");
    assert_eq!(swd.target_mut().read_u32(MOCK_RTT_ADDR + 44), 2);

    let cat_info = sample_project_info(
        "rp2040",
        "rp2040_flash_2mb",
        "cat_detector_shell",
        vec![
            StreamInfo {
                id: WIRE_STREAM_ID_DEFMT,
                name: "defmt".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::Up,
                encoding: WireStreamEncoding::Defmt,
                transports: vec![WireTransportKind::Swd],
                up_size: Some(36864),
                down_size: None,
            },
            StreamInfo {
                id: WIRE_STREAM_ID_CLI,
                name: "cli".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::UpDown,
                encoding: WireStreamEncoding::Utf8,
                transports: vec![WireTransportKind::Swd],
                up_size: Some(1024),
                down_size: Some(512),
            },
        ],
    );

    let mut session = HostWireSession::from_metadata(
        Some(&cat_info),
        WireTransportKind::Swd,
        StreamSelection::All,
    );
    assert!(session.has_defmt());
    assert!(session.has_cli_up());
    assert!(session.has_cli_down());

    // Host dispatches CLI command `"ver\n"` onto SWD Down ring.
    let down_frames = session.encode_cli_input(b"ver\n").unwrap();
    assert_eq!(down_frames.len(), 1);
    for frame in &down_frames {
        assert_eq!(swd.write_down(frame).unwrap(), frame.len());
    }
    let drained_by_target = swd.target_mut().target_drain_down();
    assert_eq!(drained_by_target, down_frames[0]);

    // Target writes:
    // 1. First fragment of a `defmt` frame (`WIRE_FLAG_MORE`)
    // 2. Echoed CLI input `"ver\r\n"` + first fragment of CLI response (`WIRE_FLAG_MORE`)
    let mut f_defmt_1 = [0u8; 64];
    let n_d1 = encode_wire_frame_cobs(
        WIRE_STREAM_ID_DEFMT,
        WIRE_FLAG_MORE,
        &[0xAA, 0xBB, 0x00],
        false,
        &mut f_defmt_1,
    )
    .unwrap();
    let mut f_cli_echo = [0u8; 64];
    let n_ce = encode_wire_frame_cobs(
        WIRE_STREAM_ID_CLI,
        WIRE_FLAG_MORE,
        b"ver\r\nXerxes ",
        false,
        &mut f_cli_echo,
    )
    .unwrap();

    swd.target_mut().target_push_up(&f_defmt_1[..n_d1]);
    swd.target_mut().target_push_up(&f_cli_echo[..n_ce]);
    swd.target_mut()
        .target_set_down_status(TargetBootState::Ready, true, 1);

    let mut raw_up = [0u8; 256];
    let n_read_1 = swd.poll_up(&mut raw_up).unwrap();
    let items_1 = session.ingest_up_bytes(&raw_up[..n_read_1]);
    assert!(
        items_1.is_empty(),
        "Incomplete fragmented frames must be buffered until terminal chunk arrives"
    );

    // Even though rings are now empty and RTT flags assert Ready+Idle(epoch=1), `ShellIdle` MUST hold off
    // while `session.reassembly` still has incomplete fragments!
    let (up_empty, down_empty) = swd.are_pipes_empty().unwrap();
    assert!(up_empty && down_empty);
    let passive_flags = swd.read_passive_status_flags().unwrap();
    let (boot_ev, idle_hold) = session.poll_lifecycle_flags(passive_flags, up_empty, down_empty);
    assert_eq!(
        boot_ev,
        Some(HostCliEvent::BootStatus {
            state: "ready".to_string(),
            boot_ready: true,
            shell_idle: true,
            epoch: 1,
        })
    );
    assert_eq!(idle_hold, None);

    // Target pushes final chunks (`flags = 0`) for both `defmt` and `cli`.
    let mut f_defmt_2 = [0u8; 64];
    let n_d2 = encode_wire_frame_cobs(
        WIRE_STREAM_ID_DEFMT,
        0,
        &[0xCC, 0xDD],
        false,
        &mut f_defmt_2,
    )
    .unwrap();
    let mut f_cli_2 = [0u8; 64];
    let n_c2 =
        encode_wire_frame_cobs(WIRE_STREAM_ID_CLI, 0, b"v0.6.0\r\n", false, &mut f_cli_2).unwrap();

    swd.target_mut().target_push_up(&f_defmt_2[..n_d2]);
    swd.target_mut().target_push_up(&f_cli_2[..n_c2]);

    let n_read_2 = swd.poll_up(&mut raw_up).unwrap();
    let items_2 = session.ingest_up_bytes(&raw_up[..n_read_2]);
    assert_eq!(
        items_2,
        vec![
            DemuxedWireItem::DefmtBytes(vec![0xAA, 0xBB, 0x00, 0xCC, 0xDD]),
            DemuxedWireItem::CliBytes(b"Xerxes v0.6.0\r\n".to_vec()),
        ]
    );

    // Now reassembly is empty and pipes are drained -> `ShellIdle(1)` fires strictly once!
    let (up_empty_2, down_empty_2) = swd.are_pipes_empty().unwrap();
    let passive_flags_2 = swd.read_passive_status_flags().unwrap();
    let (boot_ev_2, idle_epoch) =
        session.poll_lifecycle_flags(passive_flags_2, up_empty_2, down_empty_2);
    assert_eq!(boot_ev_2, None);
    assert_eq!(idle_epoch, Some(1));
    assert_eq!(
        session.poll_lifecycle_flags(passive_flags_2, true, true),
        (None, None)
    );
}

/// Shared byte queue backed by `Arc<Mutex<VecDeque<u8>>>` for pairing `BytePipeWireTransport` with `WireEndpoint`.
#[derive(Clone, Default)]
struct SharedBytePipe(Arc<Mutex<VecDeque<u8>>>);

impl Read for SharedBytePipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut guard = self.0.lock().unwrap();
        if guard.is_empty() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "pipe empty"));
        }
        let mut n = 0usize;
        for slot in buf.iter_mut() {
            let Some(b) = guard.pop_front() else {
                break;
            };
            *slot = b;
            n += 1;
        }
        Ok(n)
    }
}

impl io::Write for SharedBytePipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.0.lock().unwrap();
        guard.extend(buf.iter().copied());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct TargetPipeLink {
    up_tx: SharedBytePipe,
    down_rx: SharedBytePipe,
}

impl WireByteLink for TargetPipeLink {
    fn write_frame_atomic(&self, framed_bytes: &[u8]) -> bool {
        let mut guard = self.up_tx.0.lock().unwrap();
        guard.extend(framed_bytes.iter().copied());
        true
    }

    fn read_rx_bytes(&self, out: &mut [u8]) -> usize {
        let mut guard = self.down_rx.0.lock().unwrap();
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
        !self.down_rx.0.lock().unwrap().is_empty()
    }
}

#[test]
fn test_byte_pipe_wire_transport_end_to_end_uart_ble_protocol_with_target_endpoint() {
    // Exercises pure byte-stream mode (UART / BLE GATT) where `read_passive_status_flags()` returns `None`
    // and custom stream IDs are loaded dynamically from `.program_metadata_elf`.
    let carrier_info = sample_project_info(
        "MCXN947",
        "carrier_board",
        "carrier_board_shell",
        vec![
            StreamInfo {
                id: WIRE_STREAM_ID_DEFMT,
                name: "defmt".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::Up,
                encoding: WireStreamEncoding::Defmt,
                transports: vec![
                    WireTransportKind::Swd,
                    WireTransportKind::Uart,
                    WireTransportKind::Ble,
                ],
                up_size: Some(36864),
                down_size: None,
            },
            StreamInfo {
                id: WIRE_STREAM_ID_CLI,
                name: "cli".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::UpDown,
                encoding: WireStreamEncoding::Utf8,
                transports: vec![
                    WireTransportKind::Swd,
                    WireTransportKind::Uart,
                    WireTransportKind::Ble,
                ],
                up_size: Some(2048),
                down_size: Some(512),
            },
        ],
    );

    let up_pipe = SharedBytePipe::default();
    let down_pipe = SharedBytePipe::default();
    let mut host_transport =
        BytePipeWireTransport::new(WireTransportKind::Ble, up_pipe.clone(), down_pipe.clone());
    assert_eq!(host_transport.kind(), WireTransportKind::Ble);
    assert_eq!(host_transport.read_passive_status_flags().unwrap(), None);

    let target_link = TargetPipeLink {
        up_tx: up_pipe,
        down_rx: down_pipe,
    };
    let target_endpoint = WireEndpoint::<false>::new();

    let mut host_session = HostWireSession::from_metadata(
        Some(&carrier_info),
        WireTransportKind::Ble,
        StreamSelection::All,
    );

    // 1. Host negotiates runtime MTU down to 128 B, queries boot/idle status, pings, and sends CLI command.
    let neg_frame = host_session
        .encode_control_request(&WireControlOp::NegotiateMtu {
            max_payload_len: 128,
        })
        .unwrap();
    let query_frame = host_session
        .encode_control_request(&WireControlOp::QueryStatus)
        .unwrap();
    let ping_frame = host_session
        .encode_control_request(&WireControlOp::Ping { seq: 77 })
        .unwrap();
    let cli_frames = host_session.encode_cli_input(b"sensor status\n").unwrap();

    host_transport.write_down(&neg_frame).unwrap();
    host_transport.write_down(&query_frame).unwrap();
    host_transport.write_down(&ping_frame).unwrap();
    for f in &cli_frames {
        host_transport.write_down(f).unwrap();
    }

    // 2. Target drains RX pipe, updates MTU to 128 B, replies with MtuAck/StatusSnapshot/PingAck,
    //    reads CLI command, echoes it, and emits a 300-byte defmt frame (fragmented at 128 B!).
    let mut target_cli_rx = [0u8; 64];
    let cli_n = target_endpoint.read_cli(&target_link, &mut target_cli_rx, || {
        (TargetBootState::Ready, true, 5)
    });
    assert_eq!(&target_cli_rx[..cli_n], b"sensor status\n");
    assert_eq!(target_endpoint.negotiated_mtu(), 128);

    let large_defmt: Vec<u8> = (0..300).map(|i| (i & 0xFF) as u8).collect();
    target_endpoint.send_stream(&target_link, WIRE_STREAM_ID_CLI, b"sensor status\r\nOK\r\n");
    target_endpoint.send_stream(&target_link, WIRE_STREAM_ID_DEFMT, &large_defmt);

    // 3. Host polls `BytePipeWireTransport` in small 64-byte slices (simulating BLE GATT notifications).
    let mut items = Vec::new();
    let mut slice_buf = [0u8; 64];
    loop {
        let n = host_transport.poll_up(&mut slice_buf).unwrap();
        if n == 0 {
            break;
        }
        items.extend(host_session.ingest_up_bytes(&slice_buf[..n]));
    }

    assert_eq!(host_session.negotiated_mtu(), 128);
    assert_eq!(host_session.dropped_corrupt_frames(), 0);
    assert!(items.contains(&DemuxedWireItem::MtuNegotiated(128)));
    assert!(items.contains(&DemuxedWireItem::PingAck(77)));
    assert!(items.contains(&DemuxedWireItem::ControlBootEvent(
        HostCliEvent::BootStatus {
            state: "ready".to_string(),
            boot_ready: true,
            shell_idle: true,
            epoch: 5,
        }
    )));
    assert!(items.contains(&DemuxedWireItem::CliBytes(b"OK\r\n".to_vec())));
    assert!(items.contains(&DemuxedWireItem::DefmtBytes(large_defmt)));

    // 4. Without passive SRAM flags, `poll_lifecycle_flags(None, true, true)` uses synthesized in-band StatusSnapshot!
    let (boot_ev, idle_epoch) = host_session.poll_lifecycle_flags(None, true, true);
    assert_eq!(boot_ev, None);
    assert_eq!(idle_epoch, Some(5));
}

#[test]
fn test_transport_selection_and_uart_ble_scaffolds_enforce_stream_metadata() {
    let swd_only_info = sample_project_info(
        "rp2040",
        "cat_detector",
        "cat_detector_shell",
        vec![StreamInfo {
            id: 0,
            name: "defmt".to_string(),
            protocol_version: 1,
            direction: WireStreamDirection::Up,
            encoding: WireStreamEncoding::Defmt,
            transports: vec![WireTransportKind::Swd],
            up_size: Some(36864),
            down_size: None,
        }],
    );

    let multi_transport_info = sample_project_info(
        "MCXN947",
        "carrier_board",
        "carrier_board_shell",
        vec![
            StreamInfo {
                id: 4,
                name: "defmt".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::Up,
                encoding: WireStreamEncoding::Defmt,
                transports: vec![
                    WireTransportKind::Swd,
                    WireTransportKind::Uart,
                    WireTransportKind::Ble,
                ],
                up_size: Some(36864),
                down_size: None,
            },
            StreamInfo {
                id: 9,
                name: "cli".to_string(),
                protocol_version: 1,
                direction: WireStreamDirection::UpDown,
                encoding: WireStreamEncoding::Utf8,
                transports: vec![WireTransportKind::Swd, WireTransportKind::Uart],
                up_size: Some(2048),
                down_size: Some(512),
            },
        ],
    );

    // `cat_detector` only declares `swd` -> `--transport uart` and `--transport ble` must fail validation.
    let err_ble = TransportSelection::Ble
        .resolve(Some(&swd_only_info), false, false, false)
        .unwrap_err();
    assert!(err_ble.contains("does not declare transport 'ble'"));

    let err_uart_open = UartWireTransport::open(
        Some(&swd_only_info),
        UartTransportConfig {
            port: Some("/dev/cu.usbserial-0".to_string()),
            baud: 1_000_000,
        },
    )
    .unwrap_err();
    assert!(err_uart_open.contains("does not declare 'uart'"));

    let err_ble_open =
        BleWireTransport::open(Some(&swd_only_info), BleTransportConfig::default()).unwrap_err();
    assert!(err_ble_open.contains("does not declare 'ble'"));

    // `carrier_board` declares `swd`, `uart`, and `ble` -> Auto resolves by flag priority and scaffolds validate cleanly.
    assert_eq!(
        TransportSelection::Auto
            .resolve(Some(&multi_transport_info), false, true, false)
            .unwrap(),
        WireTransportKind::Uart
    );
    assert_eq!(
        TransportSelection::Auto
            .resolve(Some(&multi_transport_info), false, false, true)
            .unwrap(),
        WireTransportKind::Ble
    );
    assert_eq!(
        TransportSelection::Auto
            .resolve(Some(&multi_transport_info), true, true, true)
            .unwrap(),
        WireTransportKind::Swd
    );

    let uart_msg = UartWireTransport::open(
        Some(&multi_transport_info),
        UartTransportConfig {
            port: Some("/dev/cu.usbserial-cb2".to_string()),
            baud: 1_000_000,
        },
    )
    .unwrap_err();
    assert!(uart_msg.contains("UART wire transport scaffold validated"));

    let ble_msg = BleWireTransport::open(
        Some(&multi_transport_info),
        BleTransportConfig {
            device_id: Some("XERXES-CB2".to_string()),
            initial_mtu: 244,
        },
    )
    .unwrap_err();
    assert!(ble_msg.contains("BLE wire transport scaffold validated"));

    // Verify per-stream transport filtering and custom stream ID routing (id=4 for defmt on BLE; cli omits BLE!).
    let ble_session = HostWireSession::from_metadata(
        Some(&multi_transport_info),
        WireTransportKind::Ble,
        StreamSelection::All,
    );
    assert!(ble_session.has_defmt());
    assert!(!ble_session.has_cli_up());
    assert!(!ble_session.has_cli_down());

    // Verify modular `WireSessionOptions` sub-structs drive `run_wire_session` transport validation cleanly.
    let spinner = indicatif::ProgressBar::hidden();
    let dummy_elf = std::path::Path::new("nonexistent_carrier_board.elf");
    let opts = WireSessionOptions {
        target: WireTargetMetadata {
            chip: "MCXN947",
            project_info: Some(&multi_transport_info),
            table: None,
            elf_path: dummy_elf,
        },
        endpoint: WireEndpointConfig {
            transport: TransportSelection::Auto,
            streams: StreamSelection::Defmt,
            gdb_bridge: None,
            speed: 1_000,
            serial_port: None,
            baud: DEFAULT_WIRE_UART_BAUD,
            ble_device: Some("XERXES-CB2"),
            requested_mtu: Some(380),
        },
        behavior: WireAttachBehavior::default(),
        output: WireOutputConfig {
            json_events: true,
            show_raw_cli: false,
            trace: false,
            spinner: &spinner,
            log_file: None,
        },
    };
    assert_eq!(
        opts.endpoint
            .resolve_transport(opts.target.project_info)
            .unwrap(),
        WireTransportKind::Ble
    );
    let session_err = run_wire_session(opts).unwrap_err().to_string();
    assert!(session_err.contains("BLE wire transport scaffold validated"));
}
