//! SELECTs built from the plain Sequelize `FindOptions` the renderer sends
//! (`where` equality, `order`, `limit`, `offset`). Attribute names are checked
//! against the model, so renderer input never reaches the SQL text.

use crate::db::rows::{self, Model, Row};
use serde_json::Value;
use turso::Connection;

#[derive(Default)]
pub struct Find {
    pub clauses: Vec<String>,
    pub params: Vec<turso::Value>,
    pub order: Vec<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

impl Find {
    /// `where: { attr: value }`: equality, `null` as IS NULL, arrays as IN (Sequelize's shorthand).
    pub fn where_object(mut self, model: &Model, filter: Option<&Value>) -> Result<Self, String> {
        let Some(Value::Object(filter)) = filter else {
            return Ok(self);
        };
        for (attr, value) in filter {
            let column = model
                .column(attr)
                .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
            match value {
                Value::Null => self.clauses.push(format!("`{}` IS NULL", column.column)),
                Value::Array(items) => {
                    let marks = vec!["?"; items.len()].join(", ");
                    self.clauses
                        .push(format!("`{}` IN ({marks})", column.column));
                    self.params
                        .extend(items.iter().map(|item| rows::encode(item, column.kind)));
                }
                other => {
                    self.clauses.push(format!("`{}` = ?", column.column));
                    self.params.push(rows::encode(other, column.kind));
                }
            }
        }
        Ok(self)
    }

    pub fn eq(mut self, model: &Model, attr: &str, value: &Value) -> Result<Self, String> {
        let column = model
            .column(attr)
            .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
        self.clauses.push(format!("`{}` = ?", column.column));
        self.params.push(rows::encode(value, column.kind));
        Ok(self)
    }

    /// `order: [["createdAt", "DESC"], ...]`; snake_case column names are accepted too, as Sequelize does.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the conversations and documents domains order by renderer input"
        )
    )]
    pub fn order_value(mut self, model: &Model, order: Option<&Value>) -> Result<Self, String> {
        let Some(Value::Array(entries)) = order else {
            return Ok(self);
        };
        for entry in entries {
            let (attr, direction) = match entry {
                Value::Array(pair) => (
                    pair.first().and_then(Value::as_str).unwrap_or_default(),
                    pair.get(1).and_then(Value::as_str).unwrap_or("ASC"),
                ),
                Value::String(attr) => (attr.as_str(), "ASC"),
                _ => continue,
            };
            self = self.order_by(model, attr, direction)?;
        }
        Ok(self)
    }

    pub fn order_by(mut self, model: &Model, attr: &str, direction: &str) -> Result<Self, String> {
        let column = model
            .column(attr)
            .or_else(|| model.columns.iter().find(|column| column.column == attr))
            .ok_or_else(|| format!("Unknown attribute {attr} for {}", model.table))?;
        let direction = if direction.eq_ignore_ascii_case("DESC") {
            "DESC"
        } else {
            "ASC"
        };
        self.order.push(format!("`{}` {direction}", column.column));
        Ok(self)
    }

    pub fn page(mut self, limit: Option<&Value>, offset: Option<&Value>) -> Self {
        self.limit = limit.and_then(Value::as_i64);
        self.offset = offset.and_then(Value::as_i64);
        self
    }

    pub fn sql(&self, model: &Model) -> String {
        let mut sql = format!("SELECT {} FROM `{}`", model.select_list(), model.table);
        if !self.clauses.is_empty() {
            sql.push_str(&format!(" WHERE {}", self.clauses.join(" AND ")));
        }
        if !self.order.is_empty() {
            sql.push_str(&format!(" ORDER BY {}", self.order.join(", ")));
        }
        match (self.limit, self.offset) {
            (Some(limit), Some(offset)) => sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}")),
            (Some(limit), None) => sql.push_str(&format!(" LIMIT {limit}")),
            (None, Some(offset)) => sql.push_str(&format!(" LIMIT -1 OFFSET {offset}")),
            (None, None) => {}
        }
        sql
    }

    pub async fn all(self, conn: &Connection, model: &Model) -> Result<Vec<Row>, String> {
        rows::query_rows(conn, &self.sql(model), self.params).await
    }

    pub async fn first(mut self, conn: &Connection, model: &Model) -> Result<Option<Row>, String> {
        self.limit = Some(1);
        Ok(self.all(conn, model).await?.into_iter().next())
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::db::rows::{Column, Kind};
    use serde_json::json;

    const NOTE: Model = Model {
        table: "notes",
        columns: &[
            Column {
                attr: "id",
                column: "id",
                kind: Kind::Text,
            },
            Column {
                attr: "targetId",
                column: "target_id",
                kind: Kind::Text,
            },
            Column {
                attr: "createdAt",
                column: "created_at",
                kind: Kind::Date,
            },
        ],
    };

    #[test]
    fn builds_checked_sql() {
        let find = Find::default()
            .where_object(&NOTE, Some(&json!({"targetId": ["a", "b"], "id": null})))
            .unwrap()
            .order_value(&NOTE, Some(&json!([["createdAt", "DESC"]])))
            .unwrap()
            .page(Some(&json!(10)), Some(&json!(20)));
        assert_eq!(
            find.sql(&NOTE),
            "SELECT `id`, `target_id`, `created_at` FROM `notes` WHERE `target_id` IN (?, ?) AND `id` IS NULL ORDER BY `created_at` DESC LIMIT 10 OFFSET 20"
        );
        assert_eq!(find.params.len(), 2);
        assert!(
            Find::default()
                .where_object(&NOTE, Some(&json!({"x; DROP TABLE": 1})))
                .is_err()
        );
        assert!(
            Find::default()
                .order_by(&NOTE, "created_at", "desc")
                .is_ok()
        );
    }
}
