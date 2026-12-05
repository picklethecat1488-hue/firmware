use std::fs;
use std::process::Command;
use tool_common::autodetect_project_info;

#[test]
fn test_autodetect_project_info() {
    let temp_dir = std::env::temp_dir().join("autodetect_test_workspace");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let fixture_rs = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/resources/dummy_metadata_bin.rs");
    let meta_bin_path = temp_dir.join("project_metadata.bin");
    let elf_meta_bin_path = temp_dir.join("project_metadata_elf.bin");
    let bin_path = temp_dir.join("dummy_bin");

    const RP_STREAMS: &[platform::types::StreamMetadata<'static>] = &[
        platform::types::StreamMetadata {
            id: 0,
            name: "defmt",
            protocol_version: 1,
            direction: platform::types::WireStreamDirection::Up,
            encoding: platform::types::WireStreamEncoding::Defmt,
            transports: &[platform::types::WireTransportKind::Swd],
            up_size: Some(32768),
            down_size: None,
        },
        platform::types::StreamMetadata {
            id: 1,
            name: "cli",
            protocol_version: 1,
            direction: platform::types::WireStreamDirection::UpDown,
            encoding: platform::types::WireStreamEncoding::Utf8,
            transports: &[platform::types::WireTransportKind::Swd],
            up_size: Some(4096),
            down_size: Some(512),
        },
    ];

    let (writer, elf_writer) = platform::types::ProjectMetadata::serialize_pair(
        "rp2040",
        "rp2040_flash_2mb",
        "cat_detector_shell",
        false,
        platform::types::FirmwareTraceMode::None,
        4,
        4096,
        2048,
        0x10000000,
        0x101C0000,
        64 * 1024,
        0x101D0000,
        192 * 1024,
        0x101B0000,
        64 * 1024,
        RP_STREAMS,
    );
    let (release_writer, _) = platform::types::ProjectMetadata::serialize_pair(
        "rp2040",
        "rp2040_flash_2mb",
        "cat_detector_shell",
        true,
        platform::types::FirmwareTraceMode::None,
        4,
        4096,
        2048,
        0x10000000,
        0x101C0000,
        64 * 1024,
        0x101D0000,
        192 * 1024,
        0x101B0000,
        64 * 1024,
        RP_STREAMS,
    );
    let (perf_writer, _) = platform::types::ProjectMetadata::serialize_pair(
        "rp2040",
        "rp2040_flash_2mb",
        "cat_detector_shell",
        true,
        platform::types::FirmwareTraceMode::Perf,
        4,
        4096,
        2048,
        0x10000000,
        0x101C0000,
        64 * 1024,
        0x101D0000,
        192 * 1024,
        0x101B0000,
        64 * 1024,
        RP_STREAMS,
    );
    let len = writer.len;
    fs::write(&meta_bin_path, &writer.buf[..len]).unwrap();
    fs::write(&elf_meta_bin_path, &elf_writer).unwrap();

    let status = Command::new("rustc")
        .arg(&fixture_rs)
        .arg("-o")
        .arg(&bin_path)
        .env("TEST_PROJECT_METADATA_PATH", &meta_bin_path)
        .env("TEST_PROJECT_METADATA_ELF_PATH", &elf_meta_bin_path)
        .status()
        .expect("Failed to execute rustc compiler");

    assert!(status.success(), "Dummy compilation failed");

    let res = autodetect_project_info(&bin_path);

    // Clean up before asserting so we don't leave temp files behind
    let _ = fs::remove_dir_all(&temp_dir);

    assert!(
        res.is_ok(),
        "Failed to autodetect metadata: {:?}",
        res.err()
    );
    let info = res.unwrap();
    assert_eq!(info.chip, "rp2040");
    assert_eq!(info.board_type, "rp2040_flash_2mb");
    assert_eq!(info.bin_name.as_deref(), Some("cat_detector_shell"));
    assert_eq!(info.release_build, Some(false));
    assert_eq!(info.trace_mode.as_deref(), Some("none"));
    assert_eq!(
        writer.len, release_writer.len,
        "1-byte CBOR boolean release_build must have identical compact length for debug & release"
    );
    assert!(
        release_writer.len <= 12,
        "Expected ultra-compact .program_metadata <= 12 bytes with deferred .elf strings, got {}",
        release_writer.len
    );
    assert_eq!(info.program_metadata_size, len);
    assert!(info.program_metadata_size <= 12);
    let release_info = info
        .decode_target_bytes(&release_writer.buf[..release_writer.len], &[])
        .unwrap();
    assert_eq!(release_info.release_build, Some(true));
    assert_eq!(release_info.trace_mode.as_deref(), Some("none"));
    assert_eq!(release_info.board_type, "rp2040_flash_2mb");
    assert_eq!(release_info.bin_name.as_deref(), Some("cat_detector_shell"));
    assert_ne!(
        info.checksum, release_info.checksum,
        "debug vs release builds must produce distinct .program_metadata CRCs"
    );
    let perf_info = info
        .decode_target_bytes(&perf_writer.buf[..perf_writer.len], &[])
        .unwrap();
    assert_eq!(perf_info.trace_mode.as_deref(), Some("perf"));
    assert_ne!(
        release_info.checksum, perf_info.checksum,
        "different trace modes must produce distinct .program_metadata CRCs"
    );
    let (other_chip_writer, other_chip_elf_writer) =
        platform::types::ProjectMetadata::serialize_pair(
            "MCXN947",
            "carrier_board",
            "carrier_board_shell",
            true,
            platform::types::FirmwareTraceMode::None,
            128,
            8192,
            2048,
            0x0000_0000,
            0x001E_8000,
            32 * 1024,
            0x001F_0000,
            64 * 1024,
            0x001E_0000,
            32 * 1024,
            &[platform::types::StreamMetadata {
                id: 0,
                name: "defmt",
                protocol_version: 1,
                direction: platform::types::WireStreamDirection::Up,
                encoding: platform::types::WireStreamEncoding::Defmt,
                transports: &[
                    platform::types::WireTransportKind::Swd,
                    platform::types::WireTransportKind::Uart,
                    platform::types::WireTransportKind::Ble,
                ],
                up_size: Some(20480),
                down_size: None,
            }],
        );
    let other_chip_tbl =
        tool_common::DeferredElfTable::decode_bytes(&other_chip_elf_writer).unwrap();
    assert_eq!(other_chip_tbl.streams.len(), 1);

    // Verify large multi-stream metadata (> 1 KB, > 24 streams) serializes and decodes with zero hardcoded cap.
    let many_streams: Vec<platform::types::StreamMetadata<'_>> = (0u8..30u8)
        .map(|id| platform::types::StreamMetadata {
            id,
            name: "diagnostic_bulk_telemetry_stream_channel",
            protocol_version: 1,
            direction: platform::types::WireStreamDirection::UpDown,
            encoding: platform::types::WireStreamEncoding::Utf8,
            transports: &[
                platform::types::WireTransportKind::Swd,
                platform::types::WireTransportKind::Uart,
                platform::types::WireTransportKind::Ble,
            ],
            up_size: Some(65536),
            down_size: Some(4096),
        })
        .collect();
    let (large_compact, large_elf_bytes) = platform::types::ProjectMetadata::serialize_pair(
        "MCXN947",
        "carrier_board",
        "carrier_board_shell",
        true,
        platform::types::FirmwareTraceMode::Perf,
        128,
        8192,
        2048,
        0,
        0x001E_8000,
        32 * 1024,
        0x001F_0000,
        64 * 1024,
        0x001E_0000,
        32 * 1024,
        &many_streams,
    );
    assert!(
        large_elf_bytes.len() > 1500,
        "Expected large ELF metadata > 1500 B, got {}",
        large_elf_bytes.len()
    );
    assert!(large_compact.len <= 12);
    let decoded_large = tool_common::DeferredElfTable::decode_bytes(&large_elf_bytes).unwrap();
    assert_eq!(decoded_large.streams.len(), 30);
    assert_eq!(
        decoded_large.streams[29].name,
        "diagnostic_bulk_telemetry_stream_channel"
    );
    assert_eq!(
        other_chip_tbl.streams[0].transports,
        vec![
            platform::types::WireTransportKind::Swd,
            platform::types::WireTransportKind::Uart,
            platform::types::WireTransportKind::Ble,
        ]
    );
    assert_eq!(info.streams.len(), 2);
    assert!(info.supports_transport(platform::types::WireTransportKind::Swd));
    assert!(!info.supports_transport(platform::types::WireTransportKind::Ble));
    assert_eq!(
        info.stream_by_name("cli").unwrap().direction,
        platform::types::WireStreamDirection::UpDown
    );
    assert_eq!(info.stream_by_name("cli").unwrap().down_size, Some(512));
    assert_eq!(info.stream_by_name("defmt").unwrap().down_size, None);
    assert!(
        info.decode_target_bytes(
            &other_chip_writer.buf[..other_chip_writer.len],
            &[other_chip_tbl],
        )
        .is_err(),
        "rp2040 ELF probe must never match a cross-chip MCXN947 sibling table"
    );
    assert_eq!(info.flash_write_size, 4);
    assert_eq!(info.flash_erase_size, 4096);
    assert_eq!(info.stack_scan_limit, 2048);
    assert_eq!(info.flash_start, 0x10000000);
    assert_eq!(info.partitions.len(), 3);
    assert_eq!(info.partitions[0].kind, 0);
    assert_eq!(info.partitions[0].address, 0x101C0000);
    assert_eq!(info.partitions[0].size, 64 * 1024);
    assert_eq!(info.partitions[1].kind, 1);
    assert_eq!(info.partitions[1].address, 0x101D0000);
    assert_eq!(info.partitions[1].size, 192 * 1024);
    assert_eq!(info.partitions[2].kind, 2);
    assert_eq!(info.partitions[2].address, 0x101B0000);
    assert_eq!(info.partitions[2].size, 64 * 1024);
    assert_ne!(info.checksum, 0);
    assert_eq!(info.metadata_partition().unwrap().address, 0x101B0000);
    assert_eq!(info.metadata_partition().unwrap().size, 64 * 1024);

    // Corrupting a single byte must fail 16-bit CRC-16 verification
    let mut corrupted = writer.buf[..len].to_vec();
    corrupted[len - 1] ^= 0x01;
    let err = info.decode_target_bytes(&corrupted, &[]).unwrap_err();
    assert!(
        err.contains("checksum mismatch"),
        "Unexpected error: {}",
        err
    );

    let in_use_report = tool_common::InterfaceStatusReport {
        interface: tool_common::TargetInterfaceKind::SwdUsb,
        availability: tool_common::InterfaceAvailability::InUse,
        devices: vec![tool_common::EnumeratedInterfaceDevice {
            identifier: "J-Link".to_string(),
            vid_pid: Some("1366:0105".to_string()),
            serial_number: Some("000123456".to_string()),
        }],
        error: Some("USB probe 'J-Link' is currently in use".to_string()),
    };
    let in_use_json = in_use_report.to_json();
    assert!(in_use_json.contains("\"interface\":\"swd_usb\""));
    assert!(in_use_json.contains("\"availability\":\"in_use\""));
    assert!(in_use_json.contains("\"in_use\":true"));
    assert!(in_use_json.contains("\"retryable\":true"));
}

#[test]
fn test_target_elf_defers_strings_to_defmt_section() {
    use object::{Object, ObjectSection, ObjectSymbol};

    let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("Failed to locate workspace root");

    let shell_elf = workspace_root.join("target/thumbv6m-none-eabi/debug/cat_detector_shell");
    if !shell_elf.exists() {
        let status = Command::new("cargo")
            .current_dir(workspace_root)
            .args([
                "build",
                "-p",
                "cat_detector",
                "--bin",
                "cat_detector_shell",
                "--target",
                "thumbv6m-none-eabi",
            ])
            .status()
            .expect("Failed to invoke cargo build for cat_detector_shell");
        assert!(status.success(), "Target cat_detector_shell build failed");
    }

    let elf_bytes = fs::read(&shell_elf).expect("Failed to read cat_detector_shell ELF");
    let obj = object::File::parse(&*elf_bytes).expect("Failed to parse cat_detector_shell ELF");

    // 1. Verify `.defmt` section exists at VMA 0 (unallocated INFO section in .elf only)
    let defmt_sec = obj
        .section_by_name(".defmt")
        .expect("Expected .defmt section in target ELF");
    assert_eq!(
        defmt_sec.address(),
        0,
        ".defmt section must have VMA 0 so it consumes zero target Flash/SRAM"
    );
    assert!(defmt_sec.size() > 0, ".defmt section must be non-empty");

    let table = defmt_decoder::Table::parse(&elf_bytes)
        .expect("Failed to parse defmt table")
        .expect("Expected defmt symbol table in cat_detector_shell ELF");
    assert!(
        !table.is_empty(),
        "Expected interned deferred strings in .defmt symbol table"
    );

    // 2. Verify `.rodata` omits deferred welcome banners, help menus, and CLI error messages
    let rodata_bytes = obj
        .section_by_name(".rodata")
        .map(|s| s.data().unwrap_or(&[]))
        .unwrap_or(&[]);
    let rodata_lossy = String::from_utf8_lossy(rodata_bytes);

    for deferred_needle in [
        "_,,,---,,_",
        "Type 'help' to print usage.",
        "Battery management (status, test-alert)",
        "Direct thermal reading (ThermalController)",
        "Formatting successful! Telemetry cleared.",
    ] {
        assert!(
            !rodata_lossy.contains(deferred_needle),
            "Expected '{deferred_needle}' to be deferred into .defmt rather than target .rodata"
        );
    }

    // 3. Verify SWD-enabled board ELF exports both `_SEGGER_RTT` and `_XER_WIRE` in target SRAM
    for required_sym in ["_SEGGER_RTT", "_XER_WIRE"] {
        let sym_addr = obj
            .symbols()
            .find(|sym| sym.name() == Ok(required_sym))
            .map(|sym| sym.address())
            .unwrap_or_else(|| {
                panic!("Expected symbol '{required_sym}' in SWD-enabled cat_detector_shell ELF")
            });
        assert!(
            sym_addr >= 0x2000_0000,
            "Expected '{required_sym}' in target SRAM (>= 0x2000_0000), got {sym_addr:#x}"
        );
    }
}
