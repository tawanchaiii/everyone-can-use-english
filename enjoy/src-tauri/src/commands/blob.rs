//! Binary arguments. The Tauri shim (`electron-shim.ts`) sends an `ArrayBuffer` as
//! `{"$base64": "..."}`; a plain array of byte values is the other form handlers accept.

use base64::Engine;
use serde_json::Value;

pub fn decode(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Object(map) => map
            .get("$base64")
            .and_then(Value::as_str)
            .and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok()),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
            .collect(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_both_forms() {
        assert_eq!(decode(&json!({"$base64": "AQID"})), Some(vec![1, 2, 3]));
        assert_eq!(decode(&json!({"$base64": ""})), Some(vec![]));
        assert_eq!(decode(&json!([1, 2, 3])), Some(vec![1, 2, 3]));
        assert_eq!(decode(&json!([1, 300])), None);
        assert_eq!(decode(&json!("text")), None);
    }
}
