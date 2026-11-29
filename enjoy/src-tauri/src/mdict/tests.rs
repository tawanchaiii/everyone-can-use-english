//! The reader against what `@divisey/js-mdict` answered for the same files
//! (`scripts/mdict-record.mjs` writes `rust/app-cases/mdict`).

#![expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]

use super::Mdict;
use serde_json::Value;
use std::path::PathBuf;

const CASES: &str = "../rust/app-cases/mdict";

fn cases() -> Value {
    let text = std::fs::read_to_string(format!("{CASES}/cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(format!("{CASES}/fixtures/{name}"))
}

/// Compare one recorded `{ok: {keyText, definition}}` or `{error}` with the reader's answer.
fn check(case: &Value, got: Result<super::Entry, String>, what: &str) {
    match (case.get("ok"), got) {
        (Some(ok), Ok(entry)) => {
            let definition = entry.definition.map_or(Value::Null, Value::String);
            assert_eq!(ok["definition"], definition, "{what}: definition");
        }
        (None, Err(_)) => {}
        (expected, got) => panic!(
            "{what}: js gave {expected:?} / error {:?}, rust gave {:?}",
            case.get("error"),
            got.map(|entry| entry.definition)
        ),
    }
}

#[test]
fn lookups_equal_js_mdict() {
    let cases = cases();
    let lookups = cases["lookups"].as_array().unwrap();
    assert!(lookups.len() > 100);
    for case in lookups {
        let file = case["file"].as_str().unwrap();
        let word = case["word"].as_str().unwrap();
        let dict = Mdict::open(&fixture(file)).unwrap();
        check(case, dict.lookup(word), &format!("{file} lookup {word:?}"));
    }
}

#[test]
fn locates_equal_js_mdict() {
    let cases = cases();
    let locates = cases["locates"].as_array().unwrap();
    assert!(!locates.is_empty());
    for case in locates {
        let file = case["file"].as_str().unwrap();
        let key = case["key"].as_str().unwrap();
        let dict = Mdict::open(&fixture(file)).unwrap();
        check(case, dict.locate(key), &format!("{file} locate {key:?}"));
    }
}

#[test]
fn encrypted_record_blocks_are_refused_like_js_mdict() {
    // `Encrypted="1"` throws in the js-mdict constructor whatever the passcode.
    let mut bytes = std::fs::read(fixture("basic.mdx")).unwrap();
    let header_end = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize + 4;
    let header: Vec<u8> = bytes[4..header_end].to_vec();
    let text: String = String::from_utf16_lossy(
        &header
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>(),
    );
    let patched = text.replace("Encrypted=\"0\"", "Encrypted=\"1\"");
    let units: Vec<u8> = patched.encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(units.len(), header.len());
    bytes[4..header_end].copy_from_slice(&units);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("enc1.mdx");
    std::fs::write(&path, bytes).unwrap();
    assert!(Mdict::open(&path).is_err());
}
