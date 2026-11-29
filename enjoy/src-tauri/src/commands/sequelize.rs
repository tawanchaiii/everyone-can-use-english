//! The Sequelize instance behavior the record namespaces share (`cacheObjects`,
//! `transcriptions`, `segments`, `notes`): find by primary key, insert and update
//! from attribute maps, `toJSON` timestamps and the hook-less error messages.
//!
//! Values travel in their JSON form (camelCase attributes, ISO dates), the form
//! `Model::to_json` produces and `rows::encode` accepts, so a map that was just
//! inserted is also the `toJSON()` of a freshly created instance.

use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Column, Kind, Model};
use serde_json::{Map, Value};
use turso::Connection;

pub const fn col(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

/// What `Segment.findOne` throws when nothing matches: its `AfterFind` hook reads `.length` of null.
pub const NULL_LENGTH: &str = "Cannot read properties of null (reading 'length')";

pub fn now_iso() -> String {
    rows::sqlite_date_to_iso(&rows::now_sqlite_date())
}

/// `Boolean(this.syncedAt) && this.syncedAt >= this.updatedAt`, for any timestamp attribute.
pub fn stamped(values: &Map<String, Value>, attr: &str) -> bool {
    match (values.get(attr), values.get("updatedAt")) {
        (Some(Value::String(stamp)), Some(Value::String(updated))) => stamp >= updated,
        _ => false,
    }
}

/// `findByPk`: `None` for a missing or undefined key.
pub async fn find_by_pk(
    conn: &Connection,
    model: &Model,
    id: &Value,
) -> Result<Option<Map<String, Value>>, String> {
    if id.is_null() {
        return Ok(None);
    }
    Ok(Find::default()
        .eq(model, "id", id)?
        .first(conn, model)
        .await?
        .map(|row| model.to_json(&row)))
}

fn encode(column: &Column, value: &Value) -> turso::Value {
    match (column.kind, value) {
        (Kind::Json, Value::Null) => turso::Value::Null,
        (Kind::Json, other) => turso::Value::Text(other.to_string()),
        (kind, other) => rows::encode(other, kind),
    }
}

/// A unique or primary key clash surfaces as Sequelize's `UniqueConstraintError`.
fn constraint_error(error: String) -> String {
    if error.contains("UNIQUE") {
        "Validation error".into()
    } else {
        error
    }
}

pub async fn insert(
    conn: &Connection,
    model: &Model,
    values: &Map<String, Value>,
) -> Result<(), String> {
    let columns: Vec<&Column> = model
        .columns
        .iter()
        .filter(|column| values.contains_key(column.attr))
        .collect();
    let names: Vec<String> = columns.iter().map(|c| format!("`{}`", c.column)).collect();
    let sql = format!(
        "INSERT INTO `{}` ({}) VALUES ({})",
        model.table,
        names.join(", "),
        vec!["?"; columns.len()].join(", ")
    );
    let params = columns
        .iter()
        .filter_map(|column| values.get(column.attr).map(|value| encode(column, value)))
        .collect();
    rows::execute(conn, &sql, params)
        .await
        .map(|_| ())
        .map_err(constraint_error)
}

pub async fn update(
    conn: &Connection,
    model: &Model,
    id: &Value,
    changes: &Map<String, Value>,
) -> Result<(), String> {
    let columns: Vec<&Column> = model
        .columns
        .iter()
        .filter(|column| changes.contains_key(column.attr))
        .collect();
    let sets: Vec<String> = columns
        .iter()
        .map(|c| format!("`{}` = ?", c.column))
        .collect();
    let sql = format!(
        "UPDATE `{}` SET {} WHERE `id` = ?",
        model.table,
        sets.join(", ")
    );
    let mut params: Vec<turso::Value> = columns
        .iter()
        .filter_map(|column| changes.get(column.attr).map(|value| encode(column, value)))
        .collect();
    params.push(rows::encode(id, Kind::Text));
    rows::execute(conn, &sql, params)
        .await
        .map(|_| ())
        .map_err(constraint_error)
}

/// `instance.update(values)` keeps only attributes whose value changed: primitives
/// compare by value, objects and arrays always count as changed.
pub fn changed(old: Option<&Value>, new: &Value) -> bool {
    matches!(new, Value::Object(_) | Value::Array(_)) || old != Some(new)
}

/// JavaScript truthiness of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// `uuidv5(`${userId}/${md5}`, uuidv5.URL)`: the id a library file gets, the same on every machine.
pub fn content_id(backend: &Backend, md5: &str) -> Result<String, String> {
    let user_id = match backend.settings.get("user.id")? {
        Some(Value::String(id)) => id,
        Some(other) => other.to_string(),
        None => "undefined".into(),
    };
    let name = format!("{user_id}/{md5}");
    Ok(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, name.as_bytes()).to_string())
}

pub fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

/// A Sequelize instance returned from a handler reaches the renderer as its structured
/// clone: own fields only (`dataValues`, `_previousDataValues`, ...), no getters. This is
/// what `instance.update(...)` resolves to; `data` holds the stored columns.
pub fn raw_instance(data: &Map<String, Value>, attributes: &[&str]) -> Value {
    serde_json::json!({
        "dataValues": data,
        "_previousDataValues": data,
        "uniqno": 1,
        "_changed": [],
        "_options": { "isNewRecord": false, "_schema": null, "_schemaDelimiter": "", "raw": true, "attributes": attributes },
        "isNewRecord": false,
    })
}

/// The clone of an instance from `Model.create(...)`; the sqlite dialect also leaves the
/// insert's rowid on it under the key `"null"`.
pub fn raw_created_instance(data: &Map<String, Value>, rowid: i64) -> Value {
    serde_json::json!({
        "dataValues": data,
        "_previousDataValues": data,
        "uniqno": 1,
        "_changed": [],
        "_options": { "isNewRecord": true, "_schema": null, "_schemaDelimiter": "" },
        "isNewRecord": false,
        "null": rowid,
    })
}
