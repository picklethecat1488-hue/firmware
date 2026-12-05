//! Integration tests for deferred `.defmt` CLI frame decoding and RTT `ShellIdlePoller` gating.

use host_cli::{
    decode_defmt_println_to_cli_events, detect_shell_completion_event, HostCliEvent,
    ShellIdlePoller,
};
use tool_common::{RTT_SHELL_EPOCH_SHIFT, RTT_SHELL_IDLE_FLAG};

#[test]
fn test_decode_defmt_println_banner_and_indented_help_rows() {
    let banner = "\r\n       |\\      _,,,---,,_\n Zzz   /,`.-'`'    -.  ;-;;,_\n      |,4-  ) )-,_. ,\\ (  `'-'\n     '---''(_/--'  `-'\\_)  \n";
    let events = decode_defmt_println_to_cli_events(banner);
    assert_eq!(
        events,
        vec![
            HostCliEvent::CliOutput {
                text: "       |\\      _,,,---,,_".to_string(),
            },
            HostCliEvent::CliOutput {
                text: " Zzz   /,`.-'`'    -.  ;-;;,_".to_string(),
            },
            HostCliEvent::CliOutput {
                text: "      |,4-  ) )-,_. ,\\ (  `'-'".to_string(),
            },
            HostCliEvent::CliOutput {
                text: "     '---''(_/--'  `-'\\_)  ".to_string(),
            },
        ]
    );

    let indented = "  battery       Battery management (status, test-alert)";
    assert_eq!(
        decode_defmt_println_to_cli_events(indented),
        vec![HostCliEvent::CliOutput {
            text: indented.to_string(),
        }]
    );

    assert!(decode_defmt_println_to_cli_events("").is_empty());
    assert!(decode_defmt_println_to_cli_events("\r\n\x1b[2K\r\n").is_empty());
}

#[test]
fn test_decode_defmt_println_sensor_table_and_error_completion() {
    let header_and_row = "\r\nnorth                                   east                                    west                                    \n100mm (cal: 85mm)                       INVALID                                 FAILED                                  ";
    let events = decode_defmt_println_to_cli_events(header_and_row);
    assert_eq!(events.len(), 2);
    if let HostCliEvent::CliOutput { ref text } = events[0] {
        assert!(text.starts_with("north"));
        assert_eq!(text.len(), 120);
    } else {
        panic!("expected CliOutput header");
    }
    if let HostCliEvent::CliOutput { ref text } = events[1] {
        assert!(text.contains("100mm (cal: 85mm)"));
        assert!(text.contains("INVALID"));
        assert!(text.contains("FAILED"));
        assert_eq!(text.len(), 120);
    } else {
        panic!("expected CliOutput row");
    }

    // Verify `DefStr` failure formatting pairs cleanly with `detect_shell_completion_event`
    let cli_err = decode_defmt_println_to_cli_events("Command failed: Missing motor subcommand");
    assert_eq!(
        cli_err,
        vec![HostCliEvent::CliOutput {
            text: "Command failed: Missing motor subcommand".to_string(),
        }]
    );

    let completion = detect_shell_completion_event(
        "ERROR command execution failed: Missing motor subcommand (total_err=1)",
        Some(1.25),
    );
    assert_eq!(
        completion,
        Some(HostCliEvent::CommandCompleted {
            success: false,
            error: Some("Missing motor subcommand (total_err=1)".to_string()),
            device_ts: Some(1.25),
        })
    );
}

#[test]
fn test_shell_idle_poller_waits_for_both_cli_up_and_defmt_drain() {
    let mut poller = ShellIdlePoller::new();
    let idle_epoch_1: u32 = 1 | RTT_SHELL_IDLE_FLAG | (1u32 << RTT_SHELL_EPOCH_SHIFT);

    // `cli_up` is already empty (because CLI responses are emitted via `defmt::println!` on Up 0),
    // while `defmt` Up 0 still has unread bytes (`defmt_empty = false`).
    let up_empty = true;
    let down_empty = true;
    let defmt_empty = false;
    assert_eq!(
        poller.poll(idle_epoch_1, up_empty && defmt_empty, down_empty),
        None,
        "ShellIdle must not fire before pending defmt::println! CLI output frames are drained"
    );

    // Once `defmt` Up 0 drains (`defmt_empty = true`), `ShellIdle` fires once for epoch 1.
    let defmt_empty = true;
    assert_eq!(
        poller.poll(idle_epoch_1, up_empty && defmt_empty, down_empty),
        Some(1)
    );
    assert_eq!(
        poller.poll(idle_epoch_1, up_empty && defmt_empty, down_empty),
        None,
        "Duplicate poll on same idle epoch must not re-emit ShellIdle"
    );
}
