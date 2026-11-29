//! `bilingual` namespace (`src/main/bilingual-dictionary.ts`). The en-vi and vi-en SQLite
//! files are dropped (ADR-004), so this answers what `BilingualStore` answers when
//! `lib/dictionaries/<direction>.sqlite` is absent: an empty query gives no entries, a bad
//! query or direction throws, and anything else fails to open the database.

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::Value;

pub async fn handle(_backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    match channel {
        "bilingual-lookup" => Some(lookup(args)),
        _ => None,
    }
}

/// JS `\s`, which is also what `trim` removes.
fn is_js_space(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{feff}'
}

fn lookup(args: &[Value]) -> IpcResult {
    let word = match args.get(1).and_then(Value::as_str) {
        // JS counts UTF-16 code units.
        Some(word) if word.encode_utf16().count() <= 200 => word,
        _ => return Err("Invalid dictionary query".into()),
    };
    if word.chars().all(is_js_space) {
        return json(Vec::<Value>::new());
    }
    match args.first().and_then(Value::as_str) {
        Some("en-vi" | "vi-en") => Err("SQLITE_CANTOPEN: unable to open database file".into()),
        _ => Err("Unsupported dictionary direction".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_the_store_without_its_database_files() {
        assert_eq!(lookup(&[json!("vi-en"), json!(" \t ")]), Ok(json!([])));
        assert_eq!(lookup(&[json!("xx-yy"), json!("")]), Ok(json!([])));
        assert_eq!(
            lookup(&[json!("xx-yy"), json!("xin")]),
            Err("Unsupported dictionary direction".into())
        );
        assert_eq!(
            lookup(&[json!("vi-en"), json!("xin")]),
            Err("SQLITE_CANTOPEN: unable to open database file".into())
        );
        assert_eq!(
            lookup(&[json!("vi-en"), json!("x".repeat(201))]),
            Err("Invalid dictionary query".into())
        );
        assert_eq!(
            lookup(&[json!("vi-en"), json!(5)]),
            Err("Invalid dictionary query".into())
        );
    }
}
