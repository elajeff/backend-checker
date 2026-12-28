//! Reads the parameters of a statement from the messages of the PostgreSQL protocol.

use std::time::{SystemTime, UNIX_EPOCH};

/// 2000-01-01 in seconds since 1970. PostgreSQL counts from there.
const POSTGRES_EPOCH: i64 = 946_684_800;

/// The type ids from the end of a Parse message. 0 if the app left the type to the server.
pub fn types(mut from: &[u8]) -> Vec<u32> {
    let count = number(&mut from, 2).unwrap_or_default();
    (0..count)
        .map_while(|_| number(&mut from, 4))
        .map(|id| id as u32)
        .collect()
}

/// The values from a Bind message, after the names. `None` if the message is cut short.
pub fn read(mut from: &[u8], types: &[u32]) -> Option<Vec<String>> {
    let count = number(&mut from, 2)?;
    let formats = (0..count)
        .map(|_| number(&mut from, 2))
        .collect::<Option<Vec<_>>>()?;
    let count = number(&mut from, 2)?;
    (0..count as usize)
        .map(|index| {
            let length = number(&mut from, 4)? as i32;
            let Ok(length) = usize::try_from(length) else {
                return Some("null".into());
            };
            let (bytes, rest) = from.split_at_checked(length)?;
            from = rest;
            // One format counts for all of them, and none means text.
            let format = formats
                .get(index)
                .or(formats.first().filter(|_| formats.len() == 1));
            Some(match format {
                Some(1) => binary(bytes, types.get(index).copied().unwrap_or_default()),
                _ => String::from_utf8_lossy(bytes).into(),
            })
        })
        .collect()
}

fn number(from: &mut &[u8], length: usize) -> Option<i64> {
    let (bytes, rest) = from.split_at_checked(length)?;
    *from = rest;
    Some(signed(bytes))
}

fn signed(bytes: &[u8]) -> i64 {
    let negative = bytes.first().is_some_and(|byte| byte & 0x80 != 0);
    let start = if negative { -1 } else { 0 };
    bytes
        .iter()
        .fold(start, |value, byte| value << 8 | i64::from(*byte))
}

/// Without a type this goes by the length, so the text can be odd. It's still the same text for
/// the same value.
fn binary(bytes: &[u8], kind: u32) -> String {
    const BOOL: u32 = 16;
    const FLOAT8: u32 = 701;
    const TIMESTAMPS: [u32; 2] = [1114, 1184];
    match (kind, bytes.len()) {
        (BOOL, 1) => (bytes[0] == 1).to_string(),
        (FLOAT8, 8) => f64::from_bits(signed(bytes) as u64).to_string(),
        (_, 8) => {
            let value = signed(bytes);
            let time = value / 1_000_000 + POSTGRES_EPOCH;
            if TIMESTAMPS.contains(&kind) || (kind == 0 && is_recent(time)) {
                time.to_string()
            } else {
                value.to_string()
            }
        }
        (0 | 21 | 23, 2 | 4) => signed(bytes).to_string(),
        (0 | 2950, 16) => {
            let hex = hex(bytes);
            let parts = [
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..],
            ];
            parts.join("-")
        }
        // jsonb has a version number in front.
        _ => text(bytes).trim_start_matches('\u{1}').into(),
    }
}

pub fn text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) => hex(bytes),
    }
}

fn is_recent(time: i64) -> bool {
    const YEARS: i64 = 5 * 365 * 86400;
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.is_ok_and(|now| (time - now.as_secs() as i64).abs() < YEARS)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_text_and_binary() {
        let types = types(&[0, 2, 0, 0, 0, 23, 0, 0, 11, 134]);
        assert_eq!(types, [23, 2950]);
        let mut bind = vec![0, 4, 0, 1, 0, 1, 0, 0, 0, 1];
        bind.extend([0, 4]);
        bind.extend([0, 0, 0, 4, 255, 255, 255, 254]);
        bind.extend([0, 0, 0, 16]);
        bind.extend([0x11; 16]);
        bind.extend([0, 0, 0, 2, b'h', b'i']);
        bind.extend([255, 255, 255, 255]);
        assert_eq!(
            read(&bind, &types).unwrap(),
            ["-2", "11111111-1111-1111-1111-111111111111", "hi", "null"]
        );
        assert_eq!(read(&bind[..20], &types), None);
    }
}
