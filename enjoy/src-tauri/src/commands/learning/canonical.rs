//! `canonicalPayloadHash` of `src/main/learning/candidate.ts`: SHA-256 of canonical JSON
//! (keys sorted by UTF-16 code units, `JSON.stringify` number and string spellings).

use serde_json::Value;
use sha2::{Digest, Sha256};

const MAX_DEPTH: usize = 32;

pub fn payload_hash(payload: &Value) -> Result<String, String> {
    let mut out = String::new();
    canonicalize(payload, 0, &mut out)?;
    Ok(Sha256::digest(out.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn canonicalize(value: &Value, depth: usize, out: &mut String) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("invalid_payload".into());
    }
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&js_number(number)),
        Value::String(text) => out.push_str(&Value::String(text.clone()).to_string()),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonicalize(item, depth + 1, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonicalize(&map[key], depth + 1, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `JSON.stringify(number)`: shortest round-trip digits, exponent form outside 1e-7..1e21.
fn js_number(number: &serde_json::Number) -> String {
    if number.is_i64() || number.is_u64() {
        return number.to_string();
    }
    let value = number.as_f64().unwrap_or(0.0);
    if value == 0.0 {
        return "0".into();
    }
    // `{:e}` prints the shortest round-trip digits as `d.ddde<exp>`.
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let exponent: i64 = exponent.parse().unwrap_or(0);
    let k = digits.len() as i64;
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let sign = if n - 1 < 0 { '-' } else { '+' };
        let rest = if k > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        format!("{}{rest}e{sign}{}", &digits[..1], (n - 1).abs())
    };
    if value < 0.0 {
        format!("-{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_print_like_json_stringify() {
        let cases = [
            (json!(1.5), "1.5"),
            (json!(-3.25), "-3.25"),
            (json!(1e21), "1e+21"),
            (json!(1.5e-7), "1.5e-7"),
            (json!(0.000001), "0.000001"),
            (json!(123456789012.5), "123456789012.5"),
            (json!(2.0), "2"),
            (json!(42), "42"),
        ];
        for (value, expected) in cases {
            let Value::Number(number) = value else {
                continue;
            };
            assert_eq!(js_number(&number), expected);
        }
    }

    #[test]
    fn hash_sorts_keys_and_matches_node() -> Result<(), String> {
        // sha256 of `{"a":[1,"x",1.5,"é\n"],"b":null,"é":{"z":true}}`, from node:crypto.
        assert_eq!(
            payload_hash(&json!({"é": {"z": true}, "b": null, "a": [1, "x", 1.5, "é\n"]}))?,
            "42327cbac639cf99709719888e1e8155b4e3a28c2b51ab06f525089c90cadcb5"
        );
        Ok(())
    }
}
