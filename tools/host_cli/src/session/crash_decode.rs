//! Live crash-dump interception and symbolication for `defmt` frames containing `"Crash Dump: "`.

fn split_cbor_display(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut bracket_level = 0;

    let s = s.trim();
    let s = if s.starts_with('[') && s.ends_with(']') {
        &s[1..s.len() - 1]
    } else {
        s
    };

    for c in s.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                current.push(c);
            }
            '[' => {
                if !in_quotes {
                    bracket_level += 1;
                }
                current.push(c);
            }
            ']' => {
                if !in_quotes {
                    bracket_level -= 1;
                }
                current.push(c);
            }
            ',' if !in_quotes && bracket_level == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current.trim().to_string());
    }
    parts
}

fn parse_u32(s: &str) -> u32 {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or(0)
    } else {
        s.parse::<u32>().unwrap_or(0)
    }
}

fn decode_hex(s: &str) -> Vec<u8> {
    let s = s.trim().trim_start_matches("h'").trim_end_matches('\'');
    let mut bytes = Vec::new();
    let mut chars = s.chars().filter(|c| c.is_ascii_hexdigit());
    while let (Some(c1), Some(c2)) = (chars.next(), chars.next()) {
        let hex_str: String = [c1, c2].iter().collect();
        if let Ok(b) = u8::from_str_radix(&hex_str, 16) {
            bytes.push(b);
        }
    }
    bytes
}

/// Intercept and pretty-print an inline CBOR `"Crash Dump: "` `defmt` line when present.
pub(crate) fn handle_intercepted_crash_dump<R>(
    log_line: &str,
    context: &Option<addr2line::Context<R>>,
    defmt_table: Option<&defmt_decoder::Table>,
) -> Result<bool, &'static str>
where
    R: addr2line::gimli::Reader<Offset = usize>,
{
    const MAX_CORES: usize = 2;

    let Some(idx) = log_line.find("Crash Dump: ") else {
        return Ok(false);
    };
    let array_str = &log_line[idx + "Crash Dump: ".len()..];
    let parts = split_cbor_display(array_str);
    if parts.len() < 4 {
        return Err("Malformed crash dump: CBOR array has fewer than 4 elements");
    }

    let revision_hash = parts[0].trim_matches('"').to_string();
    let system_logs = decode_hex(&parts[1]);
    let uuid_bytes = decode_hex(&parts[2]);
    let mut uuid = [0u8; 16];
    if uuid_bytes.len() == 16 {
        uuid.copy_from_slice(&uuid_bytes);
    }

    let core_parts = split_cbor_display(&parts[3]);
    if core_parts.is_empty() {
        return Err("Malformed crash dump: no cores in CBOR cores array");
    }

    let parse_core = |core_str: &str| -> Result<platform::types::CoreDump, &'static str> {
        let fields = split_cbor_display(core_str);
        if fields.len() < 10 {
            return Err("Malformed core dump: fewer than 10 elements in CoreDump array");
        }
        let bt_str = fields[7].trim_matches(|c| c == '[' || c == ']');
        let backtrace: Vec<u32> = if bt_str.trim().is_empty() {
            Vec::new()
        } else {
            bt_str.split(',').map(parse_u32).collect()
        };
        let mut bt = [0u32; 32];
        for (i, &val) in backtrace.iter().enumerate().take(32) {
            bt[i] = val;
        }
        Ok(platform::types::CoreDump {
            r0: parse_u32(&fields[0]),
            r1: parse_u32(&fields[1]),
            r2: parse_u32(&fields[2]),
            r3: parse_u32(&fields[3]),
            sp: parse_u32(&fields[4]),
            lr: parse_u32(&fields[5]),
            pc: parse_u32(&fields[6]),
            backtrace: bt,
            backtrace_len: parse_u32(&fields[8]),
            panicked: fields[9].trim().parse::<bool>().unwrap_or(false),
        })
    };

    let mut cores = [platform::types::CoreDump::new(); MAX_CORES];
    for (i, part) in core_parts.iter().enumerate().take(MAX_CORES) {
        cores[i] = parse_core(part)?;
    }

    let dump = platform::types::CrashDump {
        revision_hash: &revision_hash,
        system_logs: &system_logs,
        uuid,
        cores,
    };

    tool_common::print_crash_dump(
        "🔥 TARGET DEVICE CRASH DETECTED 🔥",
        &dump,
        context,
        defmt_table,
    );
    Ok(true)
}
