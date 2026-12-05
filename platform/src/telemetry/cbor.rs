//! Compile-time CBOR serialization helpers.

/// Polynomial (`0x1021`) used for 16-bit CRC-16-CCITT metadata integrity checks.
pub const CRC16_CCITT_POLY: u16 = 0x1021;

/// Initial register value (`0xFFFF`) for 16-bit CRC-16-CCITT calculation.
pub const CRC16_CCITT_INIT: u16 = 0xFFFF;

/// Compute a 16-bit CRC-16-CCITT checksum over the first `len` bytes of `bytes`.
pub const fn crc16_ccitt_len(bytes: &[u8], len: usize) -> u16 {
    let mut crc = CRC16_CCITT_INIT;
    let mut i = 0;
    while i < len {
        crc ^= (bytes[i] as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ CRC16_CCITT_POLY;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        i += 1;
    }
    crc
}

/// Compute a 16-bit CRC-16-CCITT checksum over `bytes`.
pub const fn crc16_ccitt(bytes: &[u8]) -> u16 {
    crc16_ccitt_len(bytes, bytes.len())
}

/// Helper structure for compile-time CBOR serialization.
pub struct ConstCborWriter<const N: usize> {
    /// Internal buffer containing serialized bytes.
    pub buf: [u8; N],
    /// Current write length.
    pub len: usize,
}

impl<const N: usize> ConstCborWriter<N> {
    /// Creates a new ConstCborWriter.
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    /// Writes unencoded raw prefix/header bytes directly into the buffer.
    pub const fn write_raw_bytes(mut self, bytes: &[u8]) -> Self {
        let mut i = 0;
        while i < bytes.len() {
            self.buf[self.len] = bytes[i];
            self.len += 1;
            i += 1;
        }
        self
    }

    /// Writes a map header with a given number of fields.
    pub const fn write_map_header(mut self, size: u8) -> Self {
        self.buf[self.len] = 0xa0 + size;
        self.len += 1;
        self
    }

    /// Writes an array header with a given number of elements.
    pub const fn write_array_header(mut self, size: usize) -> Self {
        if size <= 23 {
            self.buf[self.len] = 0x80 + size as u8;
            self.len += 1;
        } else if size <= 255 {
            self.buf[self.len] = 0x98;
            self.buf[self.len + 1] = size as u8;
            self.len += 2;
        } else {
            self.buf[self.len] = 0x99;
            self.buf[self.len + 1] = (size >> 8) as u8;
            self.buf[self.len + 2] = size as u8;
            self.len += 3;
        }
        self
    }

    /// Writes a u32 key.
    pub const fn write_key(self, key: u32) -> Self {
        self.write_u32(key)
    }

    /// Writes a boolean value as a 1-byte CBOR simple value (`0xf5` for `true`, `0xf4` for `false`).
    pub const fn write_bool(mut self, val: bool) -> Self {
        self.buf[self.len] = if val { 0xf5 } else { 0xf4 };
        self.len += 1;
        self
    }

    /// Writes a CBOR `null` simple value (`0xf6`).
    pub const fn write_null(mut self) -> Self {
        self.buf[self.len] = 0xf6;
        self.len += 1;
        self
    }

    /// Writes an optional `u32` as either its CBOR unsigned integer or CBOR `null` (`0xf6`).
    pub const fn write_opt_u32(self, val: Option<u32>) -> Self {
        match val {
            Some(v) => self.write_u32(v),
            None => self.write_null(),
        }
    }

    /// Writes a u32 value in CBOR format.
    pub const fn write_u32(mut self, val: u32) -> Self {
        if val <= 23 {
            self.buf[self.len] = val as u8;
            self.len += 1;
        } else if val <= 255 {
            self.buf[self.len] = 0x18;
            self.buf[self.len + 1] = val as u8;
            self.len += 2;
        } else if val <= 65535 {
            self.buf[self.len] = 0x19;
            self.buf[self.len + 1] = (val >> 8) as u8;
            self.buf[self.len + 2] = val as u8;
            self.len += 3;
        } else {
            self.buf[self.len] = 0x1a;
            self.buf[self.len + 1] = (val >> 24) as u8;
            self.buf[self.len + 2] = (val >> 16) as u8;
            self.buf[self.len + 3] = (val >> 8) as u8;
            self.buf[self.len + 4] = val as u8;
            self.len += 5;
        }
        self
    }

    /// Writes a string slice as a CBOR string (major type 3).
    pub const fn write_str(mut self, s: &str) -> Self {
        let bytes = s.as_bytes();
        let len = bytes.len();
        if len <= 23 {
            self.buf[self.len] = 0x60 + len as u8;
            self.len += 1;
        } else if len <= 255 {
            self.buf[self.len] = 0x78;
            self.buf[self.len + 1] = len as u8;
            self.len += 2;
        } else {
            self.buf[self.len] = 0x79;
            self.buf[self.len + 1] = (len >> 8) as u8;
            self.buf[self.len + 2] = len as u8;
            self.len += 3;
        }
        let mut i = 0;
        while i < len {
            self.buf[self.len] = bytes[i];
            self.len += 1;
            i += 1;
        }
        self
    }

    /// Prepend a big-endian 16-bit CRC-16-CCITT checksum over the current serialized payload.
    pub const fn prepend_crc16(mut self) -> Self {
        let crc = crc16_ccitt_len(&self.buf, self.len);
        let mut idx = self.len;
        while idx > 0 {
            self.buf[idx + 1] = self.buf[idx - 1];
            idx -= 1;
        }
        self.buf[0] = (crc >> 8) as u8;
        self.buf[1] = (crc & 0xFF) as u8;
        self.len += 2;
        self
    }
}

impl<const N: usize> Default for ConstCborWriter<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Helper to extract exactly the active serialized bytes into a fixed-size array of length M.
pub const fn extract_bytes<const N: usize, const M: usize>(buf: [u8; N]) -> [u8; M] {
    let mut out = [0; M];
    let mut i = 0;
    while i < M {
        out[i] = buf[i];
        i += 1;
    }
    out
}

/// Zero-allocation compile-time CBOR byte-length calculator mirroring [`ConstCborWriter`].
#[derive(Clone, Copy)]
#[cfg_attr(not(all(target_arch = "arm", target_os = "none")), derive(Debug))]
pub struct ConstCborSizer {
    /// Accumulated byte length of the CBOR stream.
    pub len: usize,
}

impl Default for ConstCborSizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ConstCborSizer {
    /// Construct an empty [`ConstCborSizer`].
    pub const fn new() -> Self {
        Self { len: 0 }
    }

    /// Account for a CBOR array header of `size` elements.
    pub const fn write_array_header(mut self, size: usize) -> Self {
        self.len += if size <= 23 {
            1
        } else if size <= 255 {
            2
        } else {
            3
        };
        self
    }

    /// Account for a CBOR `u32` unsigned integer.
    pub const fn write_u32(mut self, val: u32) -> Self {
        self.len += if val <= 23 {
            1
        } else if val <= 255 {
            2
        } else if val <= 65535 {
            3
        } else {
            5
        };
        self
    }

    /// Account for a CBOR `null` (`0xf6`) value.
    pub const fn write_null(mut self) -> Self {
        self.len += 1;
        self
    }

    /// Account for an optional `u32` (`write_u32` or `write_null`).
    pub const fn write_opt_u32(self, val: Option<u32>) -> Self {
        match val {
            Some(v) => self.write_u32(v),
            None => self.write_null(),
        }
    }

    /// Account for a CBOR UTF-8 text string (`s`).
    pub const fn write_str(mut self, s: &str) -> Self {
        let len = s.len();
        self.len += if len <= 23 {
            1
        } else if len <= 255 {
            2
        } else {
            3
        } + len;
        self
    }

    /// Account for a 2-byte big-endian CRC-16-CCITT prefix.
    pub const fn prepend_crc16(mut self) -> Self {
        self.len += 2;
        self
    }
}

/// Borrowed-slice `const`-compatible CBOR writer used for exact-sized and heap-backed metadata tables.
pub struct SliceCborWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> SliceCborWriter<'a> {
    /// Wrap `buf` in a new [`SliceCborWriter`].
    pub const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, len: 0 }
    }

    /// Return the current written byte length.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Return `true` when zero bytes have been written.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Write a CBOR array header of `size` elements.
    pub const fn write_array_header(&mut self, size: usize) {
        if size <= 23 {
            self.buf[self.len] = 0x80 + size as u8;
            self.len += 1;
        } else if size <= 255 {
            self.buf[self.len] = 0x98;
            self.buf[self.len + 1] = size as u8;
            self.len += 2;
        } else {
            self.buf[self.len] = 0x99;
            self.buf[self.len + 1] = (size >> 8) as u8;
            self.buf[self.len + 2] = size as u8;
            self.len += 3;
        }
    }

    /// Write a CBOR `u32` unsigned integer.
    pub const fn write_u32(&mut self, val: u32) {
        if val <= 23 {
            self.buf[self.len] = val as u8;
            self.len += 1;
        } else if val <= 255 {
            self.buf[self.len] = 0x18;
            self.buf[self.len + 1] = val as u8;
            self.len += 2;
        } else if val <= 65535 {
            self.buf[self.len] = 0x19;
            self.buf[self.len + 1] = (val >> 8) as u8;
            self.buf[self.len + 2] = val as u8;
            self.len += 3;
        } else {
            self.buf[self.len] = 0x1a;
            self.buf[self.len + 1] = (val >> 24) as u8;
            self.buf[self.len + 2] = (val >> 16) as u8;
            self.buf[self.len + 3] = (val >> 8) as u8;
            self.buf[self.len + 4] = val as u8;
            self.len += 5;
        }
    }

    /// Write a CBOR `null` (`0xf6`) value.
    pub const fn write_null(&mut self) {
        self.buf[self.len] = 0xf6;
        self.len += 1;
    }

    /// Write an optional `u32` (`write_u32` or `write_null`).
    pub const fn write_opt_u32(&mut self, val: Option<u32>) {
        match val {
            Some(v) => self.write_u32(v),
            None => self.write_null(),
        }
    }

    /// Write a CBOR UTF-8 text string (`s`).
    pub const fn write_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = bytes.len();
        if len <= 23 {
            self.buf[self.len] = 0x60 + len as u8;
            self.len += 1;
        } else if len <= 255 {
            self.buf[self.len] = 0x78;
            self.buf[self.len + 1] = len as u8;
            self.len += 2;
        } else {
            self.buf[self.len] = 0x79;
            self.buf[self.len + 1] = (len >> 8) as u8;
            self.buf[self.len + 2] = len as u8;
            self.len += 3;
        }
        let mut i = 0;
        while i < len {
            self.buf[self.len] = bytes[i];
            self.len += 1;
            i += 1;
        }
    }

    /// Prepend a big-endian 16-bit CRC-16-CCITT checksum over the current payload and return it.
    pub const fn prepend_crc16(&mut self) -> u16 {
        let crc = crc16_ccitt_len(self.buf, self.len);
        let mut idx = self.len;
        while idx > 0 {
            self.buf[idx + 1] = self.buf[idx - 1];
            idx -= 1;
        }
        self.buf[0] = (crc >> 8) as u8;
        self.buf[1] = (crc & 0xFF) as u8;
        self.len += 2;
        crc
    }
}
