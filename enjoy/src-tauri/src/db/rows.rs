//! Rows to JSON the way a Sequelize model's `toJSON()` reached the renderer:
//! camelCase attributes, DATE as an ISO string (`Date.toJSON`), BOOLEAN as
//! true/false, JSON columns parsed.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Number, Value};
use turso::Connection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Integer,
    Real,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "no ported table has a boolean column yet; documents and learning do"
        )
    )]
    Bool,
    Json,
    Date,
}

pub struct Column {
    pub attr: &'static str,
    pub column: &'static str,
    pub kind: Kind,
}

pub struct Model {
    pub table: &'static str,
    pub columns: &'static [Column],
}

pub type Row = Vec<(String, turso::Value)>;

impl Model {
    pub fn column(&self, attr: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.attr == attr)
    }

    pub fn select_list(&self) -> String {
        self.columns
            .iter()
            .map(|column| format!("`{}`", column.column))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn to_json(&self, row: &Row) -> Map<String, Value> {
        let mut object = Map::new();
        for column in self.columns {
            let value = row
                .iter()
                .find(|(name, _)| name == column.column)
                .map(|(_, value)| value);
            object.insert(
                column.attr.to_string(),
                value.map_or(Value::Null, |value| decode(value, column.kind)),
            );
        }
        object
    }
}

/// One column value in its renderer form. A whole REAL comes back as an integer, as JS prints it.
pub fn decode(value: &turso::Value, kind: Kind) -> Value {
    match (value, kind) {
        (turso::Value::Null, _) => Value::Null,
        (turso::Value::Integer(n), Kind::Bool) => Value::Bool(*n != 0),
        (turso::Value::Text(text), Kind::Json) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        (turso::Value::Text(text), Kind::Date) => Value::String(sqlite_date_to_iso(text)),
        (turso::Value::Integer(n), _) => Value::Number((*n).into()),
        (turso::Value::Real(n), _) if n.fract() == 0.0 && n.abs() < 9.0e15 => {
            Value::Number((*n as i64).into())
        }
        (turso::Value::Real(n), _) => Number::from_f64(*n).map_or(Value::Null, Value::Number),
        (turso::Value::Text(text), _) => Value::String(text.clone()),
        (turso::Value::Blob(bytes), _) => {
            Value::Array(bytes.iter().map(|byte| Value::from(*byte)).collect())
        }
    }
}

/// Encode a renderer value for a column of `kind`, as Sequelize's sqlite dialect stores it.
pub fn encode(value: &Value, kind: Kind) -> turso::Value {
    match (value, kind) {
        (Value::Null, _) => turso::Value::Null,
        (Value::Bool(flag), _) => turso::Value::Integer(i64::from(*flag)),
        (Value::String(text), Kind::Date) => {
            turso::Value::Text(iso_to_sqlite_date(text).unwrap_or_else(|| text.clone()))
        }
        (Value::String(text), _) => turso::Value::Text(text.clone()),
        (Value::Number(n), _) => n.as_i64().map_or_else(
            || turso::Value::Real(n.as_f64().unwrap_or(0.0)),
            turso::Value::Integer,
        ),
        (Value::Array(_) | Value::Object(_), _) => turso::Value::Text(value.to_string()),
    }
}

/// `2026-11-29 12:00:00.000 +00:00` (Sequelize sqlite) to `2026-11-29T12:00:00.000Z`.
pub fn sqlite_date_to_iso(text: &str) -> String {
    DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f %:z")
        .map(|date| {
            date.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        })
        .unwrap_or_else(|_| text.to_string())
}

pub fn iso_to_sqlite_date(text: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|date| format_sqlite_date(date.with_timezone(&Utc)))
}

pub fn format_sqlite_date(date: DateTime<Utc>) -> String {
    date.format("%Y-%m-%d %H:%M:%S%.3f +00:00").to_string()
}

pub fn now_sqlite_date() -> String {
    format_sqlite_date(Utc::now())
}

pub async fn query_rows(
    conn: &Connection,
    sql: &str,
    params: Vec<turso::Value>,
) -> Result<Vec<Row>, String> {
    let mut rows = conn
        .query(sql, params)
        .await
        .map_err(|error| format!("Query failed: {error}"))?;
    let names = rows.column_names();
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .await
        .map_err(|error| format!("Query failed: {error}"))?
    {
        let mut values = Vec::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            values.push((
                name.clone(),
                row.get_value(index).map_err(|error| error.to_string())?,
            ));
        }
        out.push(values);
    }
    Ok(out)
}

pub async fn query_scalar(
    conn: &Connection,
    sql: &str,
    params: Vec<turso::Value>,
) -> Result<Option<Value>, String> {
    let rows = query_rows(conn, sql, params).await?;
    Ok(rows
        .first()
        .and_then(|row| row.first())
        .map(|(_, value)| decode(value, Kind::Text)))
}

pub async fn query_column(
    conn: &Connection,
    sql: &str,
    params: Vec<turso::Value>,
) -> Result<Vec<String>, String> {
    Ok(query_rows(conn, sql, params)
        .await?
        .iter()
        .filter_map(|row| match row.first() {
            Some((_, turso::Value::Text(text))) => Some(text.clone()),
            _ => None,
        })
        .collect())
}

pub async fn execute(
    conn: &Connection,
    sql: &str,
    params: Vec<turso::Value>,
) -> Result<u64, String> {
    conn.execute(sql, params)
        .await
        .map_err(|error| format!("Query failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dates_round_trip_between_sequelize_and_iso() {
        assert_eq!(
            sqlite_date_to_iso("2026-11-29 12:34:56.789 +00:00"),
            "2026-11-29T12:34:56.789Z"
        );
        assert_eq!(
            sqlite_date_to_iso("2026-11-29 19:34:56.789 +07:00"),
            "2026-11-29T12:34:56.789Z"
        );
        assert_eq!(sqlite_date_to_iso("not a date"), "not a date");
        assert_eq!(
            iso_to_sqlite_date("2026-11-29T12:34:56.789Z").as_deref(),
            Some("2026-11-29 12:34:56.789 +00:00")
        );
    }

    #[test]
    fn decode_follows_the_column_kind() {
        assert_eq!(decode(&turso::Value::Integer(1), Kind::Bool), json!(true));
        assert_eq!(decode(&turso::Value::Integer(0), Kind::Bool), json!(false));
        assert_eq!(
            decode(&turso::Value::Text(r#"{"a":1}"#.into()), Kind::Json),
            json!({"a": 1})
        );
        assert_eq!(
            decode(&turso::Value::Text("plain".into()), Kind::Json),
            json!("plain")
        );
        assert_eq!(decode(&turso::Value::Real(2.5), Kind::Real), json!(2.5));
        assert_eq!(decode(&turso::Value::Real(90.0), Kind::Real), json!(90));
        assert_eq!(decode(&turso::Value::Null, Kind::Date), Value::Null);
    }

    #[test]
    fn encode_matches_the_sqlite_dialect() {
        assert_eq!(encode(&json!(true), Kind::Bool), turso::Value::Integer(1));
        assert_eq!(
            encode(&json!({"a": 1}), Kind::Json),
            turso::Value::Text(r#"{"a":1}"#.into())
        );
        assert_eq!(
            encode(&json!("2026-11-29T12:34:56.789Z"), Kind::Date),
            turso::Value::Text("2026-11-29 12:34:56.789 +00:00".into())
        );
        assert_eq!(encode(&json!(3), Kind::Integer), turso::Value::Integer(3));
        assert_eq!(encode(&json!(1.5), Kind::Real), turso::Value::Real(1.5));
    }
}
