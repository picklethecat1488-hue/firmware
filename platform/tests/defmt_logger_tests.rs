#![allow(static_mut_refs)]

use platform::defmt_logger::{DefmtLogWriter, DefmtLogger, RttProtocol, RttWriter};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

struct MockWriter {
    written: Rc<RefCell<Vec<u8>>>,
    flushed: Rc<RefCell<bool>>,
}

impl RttWriter for MockWriter {
    fn write_all(&self, bytes: &[u8]) {
        self.written.borrow_mut().extend_from_slice(bytes);
    }
    fn flush(&self) {
        self.flushed.replace(true);
    }
}

#[test]
fn test_rtt_protocol_flow() {
    critical_section::with(|cs| {
        let mut buffer = platform::panic_handler::CRASH_LOG_BUFFER
            .borrow(cs)
            .borrow_mut();
        buffer.head = 0;
        buffer.wrapped = false;
        buffer.buffer.fill(0);
    });

    let written = Rc::new(RefCell::new(Vec::new()));
    let flushed = Rc::new(RefCell::new(false));
    let writer = MockWriter {
        written: Rc::clone(&written),
        flushed: Rc::clone(&flushed),
    };

    let protocol = RttProtocol::new(writer);

    protocol.acquire();
    assert!(protocol.taken.load(core::sync::atomic::Ordering::Relaxed));

    unsafe {
        protocol.write(&[0x11, 0x22, 0x33]);
        protocol.release();
    }

    assert!(!protocol.taken.load(core::sync::atomic::Ordering::Relaxed));

    let written_bytes = written.borrow();
    assert!(!written_bytes.is_empty());
    assert!(written_bytes.contains(&0x11));
    assert!(written_bytes.contains(&0x22));
    assert!(written_bytes.contains(&0x33));

    let mut crash_log_buf = [0u8; 128];
    let logs_len = critical_section::with(|cs| {
        platform::panic_handler::extract_system_logs(&cs, &mut crash_log_buf)
    });
    let crash_slice = &crash_log_buf[..logs_len];
    assert!(!crash_slice.is_empty());
    assert!(crash_slice.contains(&0x11));
}

#[test]
fn test_rtt_protocol_reentrancy_panic() {
    let writer = MockWriter {
        written: Rc::new(RefCell::new(Vec::new())),
        flushed: Rc::new(RefCell::new(false)),
    };
    let protocol = RttProtocol::new(writer);
    protocol.acquire();

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        protocol.acquire();
    }));

    unsafe {
        protocol.release();
    }

    assert!(res.is_err());
}

struct TestLoggerWriter {
    written: Arc<Mutex<Vec<u8>>>,
}

impl DefmtLogWriter for TestLoggerWriter {
    fn write_all(&self, bytes: &[u8]) {
        self.written.lock().unwrap().extend_from_slice(bytes);
    }
}

#[test]
fn test_defmt_logger_state_manager() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let writer = Box::leak(Box::new(TestLoggerWriter {
        written: Arc::clone(&written),
    }));

    DefmtLogger::set_writer(writer);

    unsafe {
        if let Some(w) = platform::defmt_logger::ACTIVE_WRITER {
            w.write_all(&[0xDE, 0xAD, 0xBE, 0xEF]);
        }
    }
    assert_eq!(*written.lock().unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);

    DefmtLogger::disable();
    unsafe {
        assert!(platform::defmt_logger::ACTIVE_WRITER.is_none());
    }

    DefmtLogger::set_writer(&platform::defmt_logger::DEFAULT_WIRE_DEFMT_WRITER);
    unsafe {
        assert!(platform::defmt_logger::ACTIVE_WRITER.is_some());
    }
}
