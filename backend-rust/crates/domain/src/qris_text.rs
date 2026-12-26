//! What a bank or e-wallet notification on the merchant's phone says: whether money went out, and how much came in.
//! The patterns are the legacy ones; digits are ASCII and word edges are ASCII, as in JavaScript.

use std::sync::LazyLock;

use regex::Regex;

const PATTERNS: [&str; 7] = [
    r"(?i)(?:dapat|terima)\s+(?:pembayaran|transfer|uang|dana)\s*(?:sebesar\s*)?Rp\.?\s*([0-9]{1,3}(?:[.,][0-9]{3})*)",
    r"(?i)(?:menerima|diterima|masuk|received|transfer\s+masuk|pembayaran\s+masuk)[^Rp0-9]*[Rp\s]*([0-9]{1,3}(?:[.,][0-9]{3})*)",
    r"(?i)Rp\s*([0-9]{1,3}(?:[.,][0-9]{3})*)(?:\s*telah\s*diterima|\s*berhasil\s*diterima)",
    r"(?i)Rp\s*([0-9]{1,3}(?:[.,][0-9]{3})*)\s+dari\s+\S+\s+berhasil\s+diterima",
    r"(?i)berhasil\s+diterima\s+Rp\s*([0-9]{1,3}(?:[.,][0-9]{3})*)",
    r"(?i)(?:kamu|anda)?\s*menerima\s+[Rp\s]*([0-9]{1,3}(?:[.,][0-9]{3})*)",
    r"(?i)Rp\s*([0-9]{1,3}(?:[.,][0-9]{3})*)\s+diterima(?-u:\b)",
];

/// A pattern that does not compile is left out; the tests use every one.
static COMPILED: LazyLock<Vec<Regex>> =
    LazyLock::new(|| PATTERNS.iter().filter_map(|p| Regex::new(p).ok()).collect());

/// Money going out also says "diterima" or "masuk"; such text must never settle a bill.
const OUTGOING: [&str; 14] = [
    "transfer ke",
    "kirim ke",
    "bayar ke",
    "berhasil bayar",
    "pembayaran berhasil ke",
    "pembelian",
    "belanja",
    "pesanan",
    "kamu membayar",
    "anda membayar",
    "transaksi keluar",
    "debit",
    "top up ke",
    "tarik tunai",
];

pub fn is_outgoing(text: &str) -> bool {
    let lower = text.to_lowercase();
    OUTGOING.iter().any(|hint| lower.contains(hint))
}

/// The amount received, from the first pattern that gives a number above zero.
pub fn incoming_amount(text: &str) -> Option<i64> {
    if is_outgoing(text) {
        return None;
    }
    COMPILED.iter().find_map(|pattern| {
        let found = pattern.captures(text)?.get(1)?;
        let digits: String = found
            .as_str()
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        digits.parse().ok().filter(|amount| *amount > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(COMPILED.len(), PATTERNS.len());
    }

    #[test]
    fn reads_what_came_in() {
        for (text, amount) in [
            ("Kamu dapat pembayaran Rp 150.123", 150_123),
            ("Anda menerima Rp50.007 dari BUDI", 50_007),
            ("Dana masuk: Rp 1.250.000", 1_250_000),
            ("Rp75,001 telah diterima", 75_001),
            ("Berhasil diterima Rp 20.000", 20_000),
            ("Rp 99.999 diterima.", 99_999),
        ] {
            assert_eq!(incoming_amount(text), Some(amount), "{text}");
        }
    }

    #[test]
    fn never_reads_money_going_out() {
        for text in [
            "Transfer ke BUDI Rp 150.000 diterima",
            "Pesanan diterima Rp 30.000",
            "Saldo Rp 10.000",
            "",
        ] {
            assert_eq!(incoming_amount(text), None, "{text}");
        }
    }
}
