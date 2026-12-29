//! The metadata pairs of an item as one text, and back.
//!
//! Every archive technology keeps an item's four fields — `data_type`,
//! `identifier`, `bytes`, `metadata` — and where the store has one text
//! column for the metadata, the pairs travel in it like this: record
//! separator between pairs, unit separator between key and value. A key or a
//! value may hold either itself, as one with a barcode's ISO/IEC 15434
//! envelope does: there each is written as a data link escape and the
//! letter ASCII's caret notation gives it, `^` or `_`, and the escape itself
//! as one and `P`. One encoding across the column
//! technologies — parquet, sqlite, sql, postgresql, mssql, mariadb — means
//! a Parquet file and a `SQLite` row read the same to an operator.
//!
//! A store whose items sit under names — file, aws-s3, azure-blob,
//! google-cloud-storage — keeps the metadata as an object of its own
//! instead: the TOML sidecar (`crate::sidecar`), which an operator reads in
//! any editor and which carries the original `data_type` and `identifier`
//! the key may not give back, and the checksum its claim is judged by
//! (`crate::named`).

/// Between pairs.
pub const PAIR: char = '\u{1e}';
/// Between a key and its value.
pub const KV: char = '\u{1f}';

/// Before what stands for a separator or for itself in a key or a value.
const ESCAPE: char = '\u{10}';
/// What a key or a value holds that is written escaped, and the letter that
/// stands for it after [`ESCAPE`].
const ESCAPED: [(char, char); 3] = [(PAIR, '^'), (KV, '_'), (ESCAPE, 'P')];

/// The pairs as the one text a store holds, written into one string sized
/// for them.
#[must_use]
pub fn encode(pairs: &[(String, String)]) -> String {
    let separators = PAIR.len_utf8() + KV.len_utf8();
    let length = pairs
        .iter()
        .map(|(key, value)| key.len() + value.len() + separators)
        .sum();
    let mut text = String::with_capacity(length);
    for (key, value) in pairs {
        // Every pair writes its unit separator, so only the first finds
        // the text empty.
        if !text.is_empty() {
            text.push(PAIR);
        }
        escape(key, &mut text);
        text.push(KV);
        escape(value, &mut text);
    }
    text
}

/// The pairs a store's text holds.
#[must_use]
pub fn decode(encoded: &str) -> Vec<(String, String)> {
    if encoded.is_empty() {
        return Vec::new();
    }
    encoded
        .split(PAIR)
        .filter_map(|pair| pair.split_once(KV))
        .map(|(key, value)| (unescaped(key), unescaped(value)))
        .collect()
}

/// `text` at the end of `out`, no separator of its own left in it.
fn escape(text: &str, out: &mut String) {
    for character in text.chars() {
        match ESCAPED.iter().find(|(held, _)| *held == character) {
            Some((_, letter)) => out.extend([ESCAPE, *letter]),
            None => out.push(character),
        }
    }
}

/// What [`escape`] was given.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        let next = characters.clone().next();
        let held = ESCAPED
            .iter()
            .find(|(_, letter)| character == ESCAPE && next == Some(*letter));
        if let Some((held, _)) = held {
            out.push(*held);
            characters.next();
        } else {
            out.push(character);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_or_a_value_holding_the_separators_and_the_escape_survives() {
        let pairs = vec![
            (
                "gs1".to_string(),
                "[)>\u{1e}06\u{1d}1T42\u{1e}\u{4}".to_string(),
            ),
            (
                "\u{1f}k\u{1e}".to_string(),
                "\u{10}\u{10}^\u{1f}\u{10}P\u{10}".to_string(),
            ),
            (String::new(), String::new()),
        ];
        let text = encode(&pairs);
        assert_eq!(decode(&text), pairs, "{text:?}");
        assert_eq!(text.matches(PAIR).count(), 2, "one between each pair");
        assert_eq!(text.matches(KV).count(), 3, "one in each pair");
    }

    #[test]
    fn pairs_survive_the_one_text() {
        let pairs = vec![
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "two words".to_string()),
        ];
        assert_eq!(decode(&encode(&pairs)), pairs);
        assert_eq!(encode(&[]), "");
        assert_eq!(decode(""), [] as [(String, String); 0]);
        assert_eq!(decode("no-unit-separator"), [] as [(String, String); 0]);
    }
}
