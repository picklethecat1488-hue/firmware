//! Integration tests for `platform::cli` deferred strings (`DefStr`, `RuntimeStr`),
//! zero-`fmt` crash filename generation, `StorageErrorKind`, and tabular diagnostic rows.

use platform::cli::{parse_bool_arg, DefStr, RuntimeStr};
use platform::mock::{MockI2c, MockI2cResolver, MockWriter};
use platform::panic_handler::{format_crash_filename, StorageErrorKind};

#[test]
fn test_def_str_and_runtime_str_formatting_and_bool_parsing() {
    let static_err: DefStr = platform::def_str!("Unknown I2C bus");
    assert_eq!(static_err.as_str(), "Unknown I2C bus");
    assert_eq!(static_err, "Unknown I2C bus");

    let res: Result<(), DefStr> = platform::def_err!("Bus arbitration lost");
    assert_eq!(res.unwrap_err().as_str(), "Bus arbitration lost");

    let mut mock_write = MockWriter::default();
    {
        let mut writer = embedded_cli::writer::Writer::new(&mut mock_write);
        let dynamic_name = String::from("motor_cal.cbor");
        platform::cli_writeln!(
            &mut writer,
            "Entry: {} ({})",
            RuntimeStr(dynamic_name.as_str()),
            static_err
        );
    }
    let rendered = core::str::from_utf8(&mock_write.buf).unwrap();
    assert_eq!(rendered.trim(), "Entry: motor_cal.cbor (Unknown I2C bus)");

    assert_eq!(parse_bool_arg("on"), Ok(true));
    assert_eq!(parse_bool_arg("TRUE"), Ok(true));
    assert_eq!(parse_bool_arg("1"), Ok(true));
    assert_eq!(parse_bool_arg("off"), Ok(false));
    assert_eq!(parse_bool_arg("False"), Ok(false));
    assert_eq!(parse_bool_arg("0"), Ok(false));
    assert_eq!(
        parse_bool_arg("maybe").unwrap_err().as_str(),
        "Expected 'on', 'off', 'true', 'false', '1', or '0'"
    );
}

#[test]
fn test_format_crash_filename_zero_fmt_boundaries() {
    let mut buf = [0u8; 32];
    assert_eq!(format_crash_filename(0, &mut buf), "crash_0.cbor");
    assert_eq!(format_crash_filename(9, &mut buf), "crash_9.cbor");
    assert_eq!(format_crash_filename(10, &mut buf), "crash_10.cbor");
    assert_eq!(format_crash_filename(99, &mut buf), "crash_99.cbor");
    assert_eq!(
        format_crash_filename(u32::MAX, &mut buf),
        "crash_4294967295.cbor"
    );
}

#[test]
fn test_storage_error_kind_classification() {
    let full: sequential_storage::Error<()> = sequential_storage::Error::FullStorage;
    let corr: sequential_storage::Error<()> = sequential_storage::Error::Corrupted {};
    let big: sequential_storage::Error<()> = sequential_storage::Error::BufferTooBig;
    let small: sequential_storage::Error<()> = sequential_storage::Error::BufferTooSmall(64);
    let item: sequential_storage::Error<()> = sequential_storage::Error::ItemTooBig;
    let flash_err: sequential_storage::Error<()> = sequential_storage::Error::Storage { value: () };

    assert_eq!(
        StorageErrorKind::from_error(&full),
        StorageErrorKind::FullStorage
    );
    assert_eq!(
        StorageErrorKind::from_error(&corr),
        StorageErrorKind::Corrupted
    );
    assert_eq!(
        StorageErrorKind::from_error(&big),
        StorageErrorKind::BufferTooBig
    );
    assert_eq!(
        StorageErrorKind::from_error(&small),
        StorageErrorKind::BufferTooSmall
    );
    assert_eq!(
        StorageErrorKind::from_error(&item),
        StorageErrorKind::ItemTooBig
    );
    assert_eq!(
        StorageErrorKind::from_error(&flash_err),
        StorageErrorKind::Storage
    );
}

#[test]
fn test_tabular_i2c_scan_and_gpio_bank_alignment() {
    let resolver = MockI2cResolver {
        i2c: core::cell::RefCell::new(MockI2c::new(0x36)),
    };
    let mut mock_write = MockWriter::default();
    {
        let mut writer = embedded_cli::writer::Writer::new(&mut mock_write);
        futures::executor::block_on(platform::i2c::handle_i2c_cli(
            &resolver,
            Some(platform::i2c::I2cSubcommand::Scan),
            false,
            None,
            None,
            None,
            None,
            &mut writer,
        ))
        .unwrap();
    }
    let scan_out = core::str::from_utf8(&mock_write.buf).unwrap();
    assert!(scan_out.contains("00:                         -- -- -- -- -- -- -- --"));
    assert!(scan_out.contains("30: -- -- -- -- -- -- 36 -- -- -- -- -- -- -- -- --"));
    assert!(scan_out.contains("70: -- -- -- -- -- -- -- --                        "));

    mock_write.buf.clear();
    {
        let mut writer = embedded_cli::writer::Writer::new(&mut mock_write);
        futures::executor::block_on(platform::gpio::handle_gpio_cli(
            &(),
            Some(platform::gpio::GpioSubcommand::Read),
            None,
            None,
            &mut writer,
        ))
        .unwrap();
    }
    let gpio_out = core::str::from_utf8(&mock_write.buf).unwrap();
    assert!(gpio_out.contains("GP0 : Alt "));
    assert!(gpio_out.contains("GP5 : 0   "));
    assert!(gpio_out.contains("GP12: Alt "));
    assert!(gpio_out.contains("GP29: 0   "));
}

#[test]
fn test_target_expect_unwraps_without_debug_bound_and_cli_table_primitives() {
    use platform::cli::table::{Hex8, PadLeft, PadRight, PaddedRow, PairCell};
    use platform::cli::TargetExpect as _;
    use platform::core_monitor::{CoreMonitorRow, CoreRowState};

    struct NonDebugError;

    let ok_res: Result<u32, NonDebugError> = Ok(99);
    assert_eq!(ok_res.target_expect(platform::def_str!("must succeed")), 99);
    assert_eq!(
        Some("active").target_expect(platform::def_str!("option present")),
        "active"
    );

    assert_eq!(
        format!(
            "{}",
            PadRight(PairCell(platform::fixed_label!("GP"), 4u32), 6)
        ),
        "GP4   "
    );
    assert_eq!(format!("{}", PadLeft(Hex8(0x3a), 4)), "  3a");

    let cells = [
        platform::fixed_label!("north"),
        platform::fixed_label!("east"),
    ];
    let header = PaddedRow {
        cells: &cells,
        col_width: 8,
        leading_crlf: false,
    };
    assert_eq!(format!("{}", header), "north   east    ");

    let core_row = CoreMonitorRow {
        cpuid: 0,
        state: CoreRowState::Running,
        last_progress_ms: 42,
        stuck: false,
        panicked: false,
        timeout_ms: 5000,
    };
    assert_eq!(
        format!("{}", core_row),
        "Core0 Running      42             false  false     5000ms"
    );
}

#[test]
#[should_panic(expected = "channel full during wake lock update")]
fn test_target_expect_panics_with_def_str_message_on_err() {
    use platform::cli::TargetExpect as _;
    struct NonDebugChannelFull;
    let err_res: Result<(), NonDebugChannelFull> = Err(NonDebugChannelFull);
    err_res.target_expect(platform::def_str!("channel full during wake lock update"));
}
