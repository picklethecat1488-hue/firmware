//! Custom `defmt` frame encoder multiplexing completed frames onto `::wire` and `CRASH_LOG_BUFFER`.

#![allow(static_mut_refs)]
#![allow(dead_code)]

/// Trait for a `defmt` log destination (`::wire`, test sink, etc.).
pub trait DefmtLogWriter: Sync + Send {
    /// Write a completed `defmt` frame to the backend.
    fn write_all(&self, bytes: &[u8]);
    /// Flush any buffered backend bytes.
    fn flush(&self) {}
}

/// [`DefmtLogWriter`] adapter multiplexing completed `defmt` frames onto [`::wire::WIRE_STREAM_ID_DEFMT`].
pub struct WireDefmtWriter;

impl DefmtLogWriter for WireDefmtWriter {
    fn write_all(&self, bytes: &[u8]) {
        ::wire::write_wire_stream(::wire::WIRE_STREAM_ID_DEFMT, bytes);
    }

    fn flush(&self) {
        ::wire::flush_wire_up();
    }
}

/// Default wire-multiplexed `defmt` writer instance.
pub static DEFAULT_WIRE_DEFMT_WRITER: WireDefmtWriter = WireDefmtWriter;

/// Active `defmt` writer destination (`Some(&DEFAULT_WIRE_DEFMT_WRITER)` by default).
pub static mut ACTIVE_WRITER: Option<&'static dyn DefmtLogWriter> =
    Some(&DEFAULT_WIRE_DEFMT_WRITER);

/// Global manager for configuring the `defmt` logging destination.
pub struct DefmtLogger;

impl DefmtLogger {
    /// Set the active global writer for `defmt` logging.
    pub fn set_writer(writer: &'static dyn DefmtLogWriter) {
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        {
            // Reference the project metadata anchor symbol to statically verify macro invocation at link time.
            extern "Rust" {
                static PROJECT_METADATA_ANCHOR: u8;
            }
            unsafe {
                let _ = core::ptr::read_volatile(&PROJECT_METADATA_ANCHOR);
            }
        }

        critical_section::with(|_| unsafe {
            ACTIVE_WRITER = Some(writer);
        });
    }

    /// Disable `defmt` upstream writer output (preserving crash-log ring capture).
    pub fn disable() {
        critical_section::with(|_| unsafe {
            ACTIVE_WRITER = None;
        });
    }
}

/// Trait representing a low-level `RttProtocol` frame sink.
pub trait RttWriter {
    /// Write a completed `defmt` frame to the sink.
    fn write_all(&self, bytes: &[u8]);
    /// Flush any pending writes to the sink.
    fn flush(&self);
}

/// Maximum buffer size for a single serialized `defmt` log frame.
pub const FRAME_BUF_SIZE: usize = 4096;

/// Generic `defmt` protocol handler managing frame encoding, dual-core reentrancy guards,
/// and dual-logging to both `writer` and `CRASH_LOG_BUFFER`.
pub struct RttProtocol<W: RttWriter> {
    /// Frame sink backend.
    pub writer: W,
    /// Guard protecting against reentrant logging calls.
    pub taken: core::sync::atomic::AtomicBool,
    /// Restore state for the critical section lock.
    pub cs_restore: core::cell::UnsafeCell<critical_section::RestoreState>,
    /// Underlying `defmt` frame encoder.
    pub encoder: core::cell::UnsafeCell<defmt::Encoder>,
    /// Buffer accumulating the current `defmt` frame bytes.
    pub frame_buf: core::cell::UnsafeCell<[u8; FRAME_BUF_SIZE]>,
    /// Length of currently buffered frame bytes.
    pub frame_len: core::cell::Cell<usize>,
}

unsafe impl<W: RttWriter> Sync for RttProtocol<W> {}

impl<W: RttWriter> RttProtocol<W> {
    /// Construct a new [`RttProtocol`] wrapping `writer`.
    pub const fn new(writer: W) -> Self {
        Self {
            writer,
            taken: core::sync::atomic::AtomicBool::new(false),
            cs_restore: core::cell::UnsafeCell::new(critical_section::RestoreState::invalid()),
            encoder: core::cell::UnsafeCell::new(defmt::Encoder::new()),
            frame_buf: core::cell::UnsafeCell::new([0u8; FRAME_BUF_SIZE]),
            frame_len: core::cell::Cell::new(0),
        }
    }

    /// Acquire the logger, panicking if called reentrantly.
    pub fn acquire(&self) {
        let restore = unsafe { critical_section::acquire() };
        // Full hardware memory barrier (`dmb sy`) required on dual-core Cortex-M0+ (RP2040 §2.3.1.2)
        // because SIO spinlocks execute on the single-cycle IOPORT bus while shared logger state and
        // `CRASH_LOG_BUFFER` reside in AHB-Lite SRAM.
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        if self.taken.load(core::sync::atomic::Ordering::Acquire) {
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            unsafe {
                critical_section::release(restore);
            }
            // Zero-argument core::panic! avoids recursive defmt::acquire() and embeds no .rodata string.
            core::panic!();
        }
        self.taken
            .store(true, core::sync::atomic::Ordering::Release);
        unsafe {
            self.cs_restore.get().write(restore);
            self.frame_len.set(0);
            let encoder: &mut defmt::Encoder = &mut *self.encoder.get();
            encoder.start_frame(|b| {
                self.write_encoded(b);
            });
        }
    }

    /// Encode and stage target log payload bytes.
    ///
    /// # Safety
    /// Must only be called after [`Self::acquire`].
    pub unsafe fn write(&self, bytes: &[u8]) {
        let encoder: &mut defmt::Encoder = &mut *self.encoder.get();
        encoder.write(bytes, |b| {
            self.write_encoded(b);
        });
    }

    /// Flush the underlying writer.
    ///
    /// # Safety
    /// Must only be called after [`Self::acquire`].
    pub unsafe fn flush(&self) {
        self.writer.flush();
    }

    /// Finalize the `defmt` frame, forward it to `writer` and `CRASH_LOG_BUFFER`, and release the lock.
    ///
    /// # Safety
    /// Must only be called after [`Self::acquire`].
    pub unsafe fn release(&self) {
        if !self.taken.load(core::sync::atomic::Ordering::Relaxed) {
            core::panic!();
        }
        let encoder: &mut defmt::Encoder = &mut *self.encoder.get();
        encoder.end_frame(|b| {
            self.write_encoded(b);
        });

        let f_len = self.frame_len.get();
        let f_ptr = self.frame_buf.get() as *const u8;
        let f_slice = core::slice::from_raw_parts(f_ptr, f_len);

        self.writer.write_all(f_slice);

        {
            let cs = critical_section::CriticalSection::new();
            if let Ok(mut buffer) = crate::panic_handler::CRASH_LOG_BUFFER
                .borrow(cs)
                .try_borrow_mut()
            {
                buffer.write_frame(f_slice);
            }
        }

        let restore = self.cs_restore.get().read();
        self.taken
            .store(false, core::sync::atomic::Ordering::Release);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        critical_section::release(restore);
    }

    fn write_encoded(&self, bytes: &[u8]) {
        let len = self.frame_len.get();
        let remaining = FRAME_BUF_SIZE - len;
        let to_copy = bytes.len().min(remaining);
        if to_copy > 0 {
            unsafe {
                let buf_ptr = self.frame_buf.get() as *mut u8;
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf_ptr.add(len), to_copy);
            }
            self.frame_len.set(len + to_copy);
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
struct TargetDefmtSink;

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl RttWriter for TargetDefmtSink {
    fn write_all(&self, bytes: &[u8]) {
        unsafe {
            if let Some(writer) = ACTIVE_WRITER {
                writer.write_all(bytes);
            }
        }
    }

    fn flush(&self) {
        unsafe {
            if let Some(writer) = ACTIVE_WRITER {
                writer.flush();
            }
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
static DEFMT_ENCODER: RttProtocol<TargetDefmtSink> = RttProtocol::new(TargetDefmtSink);

#[cfg(all(target_arch = "arm", target_os = "none"))]
#[defmt::global_logger]
struct Logger;

#[cfg(all(target_arch = "arm", target_os = "none"))]
unsafe impl defmt::Logger for Logger {
    fn acquire() {
        DEFMT_ENCODER.acquire();
    }
    unsafe fn write(bytes: &[u8]) {
        DEFMT_ENCODER.write(bytes);
    }
    unsafe fn flush() {
        DEFMT_ENCODER.flush();
    }
    unsafe fn release() {
        DEFMT_ENCODER.release();
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
defmt::timestamp!("{=u64:us}", embassy_time::Instant::now().as_micros());
