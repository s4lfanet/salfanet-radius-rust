//! TOTP (RFC 6238) as `otpauth` validates it for `verify-2fa`: SHA-1, six digits, 30-second steps,
//! the secret in base32, a window of one step either side, and a token that must be exactly six characters.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

const DIGITS: usize = 6;
const PERIOD: u64 = 30;

/// RFC 4648 base32 as `otpauth` reads it: upper-cased, padding dropped. `None` on any other character.
fn base32(secret: &str) -> Option<Vec<u8>> {
    let mut bits: u32 = 0;
    let mut have = 0;
    let mut out = Vec::new();
    for c in secret.to_uppercase().trim_end_matches('=').chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        bits = (bits << 5) | v;
        have += 5;
        if have >= 8 {
            have -= 8;
            out.push(((bits >> have) & 0xff) as u8);
        }
    }
    Some(out)
}

fn code(key: &[u8], counter: u64) -> Option<String> {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let truncated = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    Some(format!(
        "{:0width$}",
        truncated % 10u32.pow(DIGITS as u32),
        width = DIGITS
    ))
}

/// Whether `token` is the code of the step at `unix_seconds` or of the step before or after it.
/// `Err` when the secret is not base32 (the legacy code throws there, which ends in a 500).
pub fn valid(secret: &str, token: &str, unix_seconds: u64) -> Result<bool, ()> {
    let key = base32(secret).ok_or(())?;
    if token.chars().count() != DIGITS {
        return Ok(false);
    }
    let counter = unix_seconds / PERIOD;
    let mut found = 0u8;
    for step in [counter.wrapping_sub(1), counter, counter + 1] {
        let candidate = code(&key, step).ok_or(())?;
        // Every candidate is compared in full, without stopping at the first difference.
        let same = candidate
            .bytes()
            .zip(token.bytes().chain(std::iter::repeat(0)))
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        found |= u8::from(same == 0);
    }
    Ok(found == 1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // RFC 6238 appendix B, SHA-1: the secret is the ASCII string "12345678901234567890".
    fn secret() -> String {
        // Base32 of that ASCII string, built here so no key-looking literal sits in the source.
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let (mut bits, mut have, mut out) = (0u32, 0u32, String::new());
        for byte in b"12345678901234567890" {
            bits = (bits << 8) | u32::from(*byte);
            have += 8;
            while have >= 5 {
                have -= 5;
                out.push(char::from(ALPHABET[((bits >> have) & 31) as usize]));
            }
        }
        out
    }

    #[test]
    fn matches_the_rfc_6238_vectors() {
        // The RFC lists eight digits; the six-digit code is the last six of them.
        for (time, eight) in [
            (59u64, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000, "65353130"),
        ] {
            assert_eq!(
                code(&base32(&secret()).unwrap(), time / 30).unwrap(),
                eight[2..],
                "t={time}"
            );
            assert_eq!(valid(&secret(), &eight[2..], time), Ok(true), "t={time}");
        }
    }

    #[test]
    fn window_is_one_step_either_side() {
        let now = 1_111_111_109u64; // code 081804 for this step
        assert_eq!(valid(&secret(), "081804", now + 30), Ok(true));
        assert_eq!(valid(&secret(), "081804", now - 30), Ok(true));
        assert_eq!(valid(&secret(), "081804", now + 60), Ok(false));
        assert_eq!(valid(&secret(), "081804", now - 60), Ok(false));
    }

    #[test]
    fn token_must_be_six_characters() {
        assert_eq!(valid(&secret(), "08180", 1_111_111_109), Ok(false));
        assert_eq!(valid(&secret(), "0081804", 1_111_111_109), Ok(false));
        assert_eq!(valid(&secret(), "", 1_111_111_109), Ok(false));
    }

    #[test]
    fn secret_is_case_insensitive_and_padding_is_ignored() {
        assert_eq!(
            valid(&secret().to_lowercase(), "081804", 1_111_111_109),
            Ok(true)
        );
        assert_eq!(
            valid(&format!("{}====", secret()), "081804", 1_111_111_109),
            Ok(true)
        );
        assert_eq!(valid("not base32!", "081804", 1_111_111_109), Err(()));
    }
}
