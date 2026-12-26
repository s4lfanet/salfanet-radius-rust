//! Reading a static QRIS code (EMVCo TLV): its checksum and the merchant it names.
//!
//! Positions count UTF-16 units, as the legacy JavaScript does. Real codes are ASCII.

/// CRC-16/CCITT-FALSE.
fn crc16(units: &[u16]) -> u16 {
    let mut crc = 0xFFFF_u32;
    for &unit in units {
        crc ^= u32::from(unit) << 8;
        for _ in 0..8 {
            let shifted = crc << 1;
            crc = if crc & 0x8000 != 0 {
                shifted ^ 0x1021
            } else {
                shifted
            } & 0xFFFF;
        }
    }
    u16::try_from(crc & 0xFFFF).unwrap_or_default()
}

/// Whether the last four characters are the checksum of the rest.
pub fn is_valid(code: &str) -> bool {
    let units: Vec<u16> = code.encode_utf16().collect();
    if units.len() < 10 {
        return false;
    }
    let (data, given) = units.split_at(units.len() - 4);
    String::from_utf16_lossy(given).to_uppercase() == format!("{:04X}", crc16(data))
}

/// The number at the start of a two-character field, as JavaScript `parseInt` reads it.
fn leading_number(units: &[u16]) -> Option<usize> {
    let text = String::from_utf16_lossy(units);
    let text = text.trim_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// `(tag, value)` pairs, up to the first field that does not fit.
fn fields(data: &[u16]) -> Vec<(&[u16], &[u16])> {
    let mut found = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let (head, body) = rest.split_at(4);
        let (tag, length) = head.split_at(2);
        let Some(length) = leading_number(length).filter(|n| *n <= body.len()) else {
            break;
        };
        let (value, after) = body.split_at(length);
        found.push((tag, value));
        rest = after;
    }
    found
}

#[derive(Debug, PartialEq, Eq)]
pub struct Merchant {
    pub name: String,
    pub city: String,
    pub id: String,
}

pub fn merchant(code: &str) -> Merchant {
    let units: Vec<u16> = code.encode_utf16().collect();
    let top = fields(&units);
    let tagged = |wanted: &str| {
        top.iter()
            .find(|(tag, _)| String::from_utf16_lossy(tag) == wanted)
            .map(|(_, value)| String::from_utf16_lossy(value))
            .unwrap_or_default()
    };
    // Tags 26 to 51 are the merchant accounts; sub-field 02, else 03, is the id.
    let id = top
        .iter()
        .filter(|(tag, _)| leading_number(tag).is_some_and(|n| (26..=51).contains(&n)))
        .find_map(|(_, value)| {
            let inner = fields(value);
            ["02", "03"].iter().find_map(|wanted| {
                inner
                    .iter()
                    .find(|(tag, _)| String::from_utf16_lossy(tag) == *wanted)
                    .map(|(_, value)| String::from_utf16_lossy(value))
                    .filter(|value| !value.is_empty())
            })
        })
        .unwrap_or_default();
    Merchant {
        name: tagged("59"),
        city: tagged("60"),
        id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(body: &str) -> String {
        let data = format!("{body}6304");
        let units: Vec<u16> = data.encode_utf16().collect();
        format!("{data}{:04X}", crc16(&units))
    }

    #[test]
    fn checksum_matches_the_published_check_value() {
        let units: Vec<u16> = "123456789".encode_utf16().collect();
        assert_eq!(crc16(&units), 0x29B1);
    }

    #[test]
    fn a_code_is_checked_and_read() {
        let code = sealed("00020101021126180204ID12030500001" /* account */);
        assert!(is_valid(&code));
        assert!(!is_valid(&format!("x{code}")));
        assert!(!is_valid("6304"));
        let code = sealed("00020126080204ID125904Toko6007Bandung");
        assert_eq!(
            merchant(&code),
            Merchant {
                name: "Toko".into(),
                city: "Bandung".into(),
                id: "ID12".into()
            }
        );
    }
}
