//! What the four chat namespaces share: the slice of Sequelize they lean on
//! (insert, update of changed fields, `NOT NULL` validation, `Op.like`) and the
//! `db-on-transaction` events their model hooks send.

use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Model, Row};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value};
use std::sync::Mutex;
use turso::Connection;

pub type Obj = Map<String, Value>;

/// A `db-on-transaction` payload, sent once the handler's work is committed.
pub struct Event {
    pub model: &'static str,
    pub id: Value,
    pub action: &'static str,
    pub record: Value,
}

pub fn event(model: &'static str, action: &'static str, record: Obj) -> Event {
    Event {
        model,
        id: record.get("id").cloned().unwrap_or_default(),
        action,
        record: Value::Object(record),
    }
}

pub fn emit_all(backend: &Backend, events: Vec<Event>) {
    for event in events {
        backend.notify(event.model, &event.id, event.action, event.record);
    }
}

/// Electron delivers some hook events after the call returned: the writes sit behind the
/// open transaction's lock for seconds, and the recordings show them inside a later call.
/// Keep that: hold the event and send it with the next chat call.
pub fn defer(backend: &Backend, event: Event) {
    if let Ok(mut late) = backend.late_events.lock() {
        late.push((event.model, event.id, event.action, event.record));
    }
}

pub fn flush_late(backend: &Backend) {
    let late = backend
        .late_events
        .lock()
        .map(|mut late| std::mem::take(&mut *late))
        .unwrap_or_default();
    for (model, id, action, record) in late {
        backend.notify(model, &id, action, record);
    }
}

/// `new Date()` as the model hooks stamp it. Strictly increasing, so rows touched in the
/// same millisecond still sort in the order they were touched.
pub fn now() -> DateTime<Utc> {
    static LAST: Mutex<i64> = Mutex::new(0);
    let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *last = Utc::now().timestamp_millis().max(*last + 1);
    DateTime::from_timestamp_millis(*last).unwrap_or_else(Utc::now)
}

pub fn now_iso() -> Value {
    Value::String(now().to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// The options object of a bridge call (`args[0]`), empty when missing.
pub fn object_arg(value: Option<&Value>) -> Obj {
    match value {
        Some(Value::Object(object)) => object.clone(),
        _ => Obj::new(),
    }
}

pub fn str_arg(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

/// JavaScript truthiness for the JSON values a renderer can send.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(_) => true,
    }
}

pub fn str_of(object: &Obj, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub async fn find_by_id(conn: &Connection, model: &Model, id: &str) -> Result<Option<Row>, String> {
    Find::default()
        .eq(model, "id", &Value::String(id.into()))?
        .first(conn, model)
        .await
}

/// `Model.create` for the attributes in `values` (the others take the column default).
pub async fn insert(
    conn: &Connection,
    model: &Model,
    values: &[(String, Value)],
) -> Result<(), String> {
    let mut columns = Vec::new();
    let mut params = Vec::new();
    for (attr, value) in values {
        let column = model
            .column(attr)
            .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
        columns.push(format!("`{}`", column.column));
        params.push(rows::encode(value, column.kind));
    }
    let marks = (1..=params.len())
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO `{}` ({}) VALUES ({marks})",
        model.table,
        columns.join(", ")
    );
    rows::execute(conn, &sql, params).await.map(|_| ())
}

/// `instance.update`: write the changed attributes, and `updatedAt` when asked to.
pub async fn update(
    conn: &Connection,
    model: &Model,
    id: &str,
    changes: &[(String, Value)],
    stamp: bool,
) -> Result<(), String> {
    let mut sets = Vec::new();
    let mut params = Vec::new();
    let stamp_value = now_iso();
    let stamped: Vec<(String, Value)> = if stamp {
        vec![("updatedAt".to_string(), stamp_value)]
    } else {
        Vec::new()
    };
    for (attr, value) in changes.iter().chain(&stamped) {
        let column = model
            .column(attr)
            .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
        params.push(rows::encode(value, column.kind));
        sets.push(format!("`{}` = ?{}", column.column, params.len()));
    }
    if sets.is_empty() {
        return Ok(());
    }
    params.push(id.into());
    let sql = format!(
        "UPDATE `{}` SET {} WHERE `id` = ?{}",
        model.table,
        sets.join(", "),
        params.len()
    );
    rows::execute(conn, &sql, params).await.map(|_| ())
}

/// Bump `updatedAt` only (`changed("updatedAt", true)` plus `update({ updatedAt })`).
pub async fn touch(conn: &Connection, model: &Model, id: &str) -> Result<(), String> {
    update(conn, model, id, &[], true).await
}

pub async fn delete_by(
    conn: &Connection,
    table: &str,
    column: &str,
    value: &str,
) -> Result<(), String> {
    rows::execute(
        conn,
        &format!("DELETE FROM `{table}` WHERE `{column}` = ?1"),
        vec![value.into()],
    )
    .await
    .map(|_| ())
}

/// Attributes of `data` that differ from the instance, as `Model#set` marks them changed.
/// `id` and the timestamps are never taken from the caller.
pub fn changes(model: &Model, current: &Obj, data: &Obj) -> Vec<(String, Value)> {
    data.iter()
        .filter(|(attr, value)| {
            !matches!(attr.as_str(), "id" | "createdAt" | "updatedAt")
                && model.column(attr).is_some()
                && current.get(*attr) != Some(*value)
        })
        .map(|(attr, value)| (attr.clone(), value.clone()))
        .collect()
}

/// Sequelize's `ValidationError` text for `allowNull: false` attributes that are null.
pub fn not_null(model: &str, checks: &[(&str, bool)]) -> Result<(), String> {
    let lines: Vec<String> = checks
        .iter()
        .filter(|(_, is_null)| *is_null)
        .map(|(attr, _)| format!("notNull Violation: {model}.{attr} cannot be null"))
        .collect();
    if lines.is_empty() {
        Ok(())
    } else {
        Err(lines.join(",\n"))
    }
}

pub fn is_null(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null))
}

/// `where` and `order`/`limit`/`offset` of a `findAll`, with the `query` text matched
/// against `query_attr` by `LIKE %query%` (it replaces a `where` entry on that attribute).
/// `scope_order` always comes first, as a model's default scope merges with the caller's `order`.
pub fn build_find(
    model: &Model,
    options: &Obj,
    query_attr: Option<&str>,
    scope_order: &[(&str, &str)],
    default_order: &[(&str, &str)],
) -> Result<Find, String> {
    let mut filter = object_arg(options.get("where"));
    let query = options
        .get("query")
        .and_then(Value::as_str)
        .filter(|query| !query.is_empty());
    if let (Some(attr), Some(_)) = (query_attr, query) {
        filter.remove(attr);
    }
    let mut find = Find::default().where_object(model, Some(&Value::Object(filter)))?;
    if let (Some(attr), Some(query)) = (query_attr, query) {
        let column = model
            .column(attr)
            .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
        find.clauses.push(format!("`{}` LIKE ?", column.column));
        find.params.push(format!("%{query}%").into());
    }
    for (attr, direction) in scope_order {
        find = find.order_by(model, attr, direction)?;
    }
    match options.get("order") {
        Some(order) if !order.is_null() => find = find.order_value(model, Some(order))?,
        _ => {
            for (attr, direction) in default_order {
                find = find.order_by(model, attr, direction)?;
            }
        }
    }
    Ok(find.page(options.get("limit"), options.get("offset")))
}

/// JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_the_browser() {
        assert_eq!(encode_uri_component("Alice 2"), "Alice%202");
        assert_eq!(
            encode_uri_component("a-b_c.d!e~f*g'(h)"),
            "a-b_c.d!e~f*g'(h)"
        );
        assert_eq!(encode_uri_component("ก"), "%E0%B8%81");
    }

    #[test]
    fn timestamps_never_repeat() {
        let first = now();
        assert!(now() > first);
    }

    #[test]
    fn not_null_lists_every_violation() {
        assert!(not_null("Chat", &[("name", false)]).is_ok());
        assert_eq!(
            not_null("ChatMember", &[("chatId", true), ("userId", false), ("userType", true)]),
            Err("notNull Violation: ChatMember.chatId cannot be null,\nnotNull Violation: ChatMember.userType cannot be null".into())
        );
    }
}
