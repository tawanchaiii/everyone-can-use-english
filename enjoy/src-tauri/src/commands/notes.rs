//! `notes` namespace (`src/main/db/handlers/notes-handler.ts`,
//! `src/main/db/models/note.ts`).

use super::segments;
use super::sequelize::{self, changed, col, find_by_pk, now_iso, stamped};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model, Row};
use crate::ipc::IpcResult;
use serde_json::{Map, Value};
use turso::Connection;

pub const MODEL: Model = Model {
    table: "notes",
    columns: &[
        col("id", "id", Kind::Text),
        col("targetId", "target_id", Kind::Text),
        col("targetType", "target_type", Kind::Text),
        col("content", "content", Kind::Text),
        col("parameters", "parameters", Kind::Json),
        col("syncedAt", "synced_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !channel.starts_with("notes-") {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let first = args.first().cloned().unwrap_or(Value::Null);
    match channel {
        "notes-group-by-target" => group_by_target(backend, &conn, &first).await,
        "notes-group-by-segment" => {
            group_by_segment(backend, &conn, &first, args.get(1).unwrap_or(&Value::Null)).await
        }
        "notes-find-all" => find_all(backend, &conn, &first).await,
        "notes-find" => find(&conn, &first).await,
        "notes-update" => update(backend, &conn, &first, args.get(1)).await,
        "notes-delete" => delete(backend, &conn, &first).await,
        _ => create(backend, &conn, &first).await,
    }
}

/// `note.toJSON()`: `isSynced` first.
fn to_json(mut values: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.append(&mut values);
    out
}

/// `Note.notify`: the record carries its segment. The `Segment.findOne` inside throws when
/// the segment is gone, in a promise nobody awaits, so no event goes out then.
async fn notify(backend: &Backend, conn: &Connection, values: &Map<String, Value>, action: &str) {
    let target_id = values.get("targetId").unwrap_or(&Value::Null);
    let Ok(segment) = segments::find_by_pk(backend, conn, target_id).await else {
        return;
    };
    let mut record = to_json(values.clone());
    record.insert("segment".into(), Value::Object(segment));
    backend.notify(
        "Note",
        values.get("id").unwrap_or(&Value::Null),
        action,
        Value::Object(record),
    );
}

async fn find_row(conn: &Connection, id: &Value) -> Result<Option<Map<String, Value>>, String> {
    find_by_pk(conn, &MODEL, id).await
}

/// Electron returns the created Sequelize instance itself, so the renderer receives its
/// structured clone (ADR-007; nothing in the renderer reads it).
async fn create(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let field = |attr: &str| params.get(attr).cloned().unwrap_or(Value::Null);
    match params.get("targetType").and_then(Value::as_str) {
        Some("Segment") => {
            segments::find_by_pk(backend, conn, &field("targetId")).await?;
        }
        _ => return Err("Invalid target".into()),
    }
    let content = params
        .get("content")
        .filter(|content| !content.is_null())
        .ok_or("notNull Violation: Note.content cannot be null")?;
    let now = Value::String(now_iso());
    let record = Map::from_iter([
        (
            "id".to_string(),
            Value::String(uuid::Uuid::new_v4().to_string()),
        ),
        ("targetId".into(), field("targetId")),
        ("targetType".into(), field("targetType")),
        ("content".into(), content.clone()),
        (
            "parameters".into(),
            params
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new())),
        ),
        ("createdAt".into(), now.clone()),
        ("updatedAt".into(), now),
    ]);
    sequelize::insert(conn, &MODEL, &record).await?;
    let rowid = conn.last_insert_rowid();
    notify(backend, conn, &record, "create").await;
    Ok(sequelize::raw_created_instance(&record, rowid))
}

async fn find(conn: &Connection, id: &Value) -> IpcResult {
    let note = find_row(conn, id)
        .await?
        .ok_or("Cannot read properties of null (reading 'toJSON')")?;
    Ok(Value::Object(to_json(note)))
}

async fn update(
    backend: &Backend,
    conn: &Connection,
    id: &Value,
    params: Option<&Value>,
) -> IpcResult {
    let mut note = find_row(conn, id).await?.ok_or("Note not found")?;
    let mut changes: Map<String, Value> = ["content", "parameters"]
        .into_iter()
        .filter_map(|attr| Some((attr.to_string(), params?.get(attr)?.clone())))
        .filter(|(attr, new)| changed(note.get(attr), new))
        .collect();
    if changes.get("content").is_some_and(Value::is_null) {
        return Err("notNull Violation: Note.content cannot be null".into());
    }
    if !changes.is_empty() {
        changes.insert("updatedAt".into(), Value::String(now_iso()));
        sequelize::update(conn, &MODEL, id, &changes).await?;
        note.extend(changes);
        notify(backend, conn, &note, "update").await;
    }
    Ok(Value::Object(to_json(note)))
}

async fn delete(backend: &Backend, conn: &Connection, id: &Value) -> IpcResult {
    let note = find_row(conn, id).await?.ok_or("Note not found")?;
    rows::execute(
        conn,
        "DELETE FROM `notes` WHERE `id` = ?1",
        vec![rows::encode(id, Kind::Text)],
    )
    .await?;
    notify(backend, conn, &note, "destroy").await;
    Ok(Value::Null)
}

async fn find_all(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let truthy = |attr: &str| {
        params.get(attr).is_some_and(|value| {
            value.as_str().is_none_or(|text| !text.is_empty()) && !value.is_null()
        })
    };
    let filter = if truthy("targetId") && truthy("targetType") {
        Some(Value::Object(Map::from_iter(
            ["targetId", "targetType"]
                .into_iter()
                .filter_map(|attr| Some((attr.to_string(), params.get(attr)?.clone()))),
        )))
    } else {
        None
    };
    let rows = Find::default()
        .where_object(&MODEL, filter.as_ref())?
        .order_by(&MODEL, "createdAt", "DESC")?
        .page(params.get("limit"), params.get("offset"))
        .all(conn, &MODEL)
        .await?;
    let user_data = backend.user_data_path()?;
    let mut out = Vec::new();
    for row in rows {
        let mut note = to_json(MODEL.to_json(&row));
        let segment = sequelize::find_by_pk(
            conn,
            &segments::MODEL,
            note.get("targetId").unwrap_or(&Value::Null),
        )
        .await?;
        note.insert(
            "segment".into(),
            segment.map_or(Value::Null, |segment| {
                Value::Object(segments::to_json(user_data.as_deref(), segment))
            }),
        );
        out.push(Value::Object(note));
    }
    Ok(Value::Array(out))
}

/// The segment columns of a `LEFT JOIN`, aliased `s_<column>`.
fn segment_columns(model: &Model) -> String {
    model
        .columns
        .iter()
        .map(|column| format!("s.`{0}` AS `s_{0}`", column.column))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The joined segment of one result row, as a row of its own; `None` when the join found nothing.
fn joined_segment(row: &Row) -> Option<Row> {
    let columns: Row = row
        .iter()
        .filter_map(|(name, value)| Some((name.strip_prefix("s_")?.to_string(), value.clone())))
        .collect();
    let found = columns
        .iter()
        .any(|(name, value)| name == "id" && !matches!(value, turso::Value::Null));
    found.then_some(columns)
}

fn count_row(row: &Row, note: &mut Map<String, Value>) {
    for (name, value) in row {
        match (name.as_str(), value) {
            ("target_id", turso::Value::Text(id)) => {
                note.insert("targetId".into(), id.clone().into())
            }
            ("target_type", turso::Value::Text(kind)) => {
                note.insert("targetType".into(), kind.clone().into())
            }
            ("count", turso::Value::Integer(count)) => note.insert("count".into(), (*count).into()),
            _ => None,
        };
    }
}

async fn group_by_target(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let mut sql = format!(
        "SELECT n.`target_id` AS `target_id`, n.`target_type` AS `target_type`, COUNT(n.`id`) AS `count`, {} \
         FROM `notes` AS n LEFT OUTER JOIN `segments` AS s ON n.`target_id` = s.`id` \
         GROUP BY n.`target_id`, n.`target_type` ORDER BY n.`created_at` DESC",
        segment_columns(&segments::MODEL)
    );
    match (
        params.get("limit").and_then(Value::as_i64),
        params.get("offset").and_then(Value::as_i64),
    ) {
        (Some(limit), Some(offset)) => sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}")),
        (Some(limit), None) => sql.push_str(&format!(" LIMIT {limit}")),
        (None, Some(offset)) => sql.push_str(&format!(" LIMIT -1 OFFSET {offset}")),
        (None, None) => {}
    }
    let user_data = backend.user_data_path()?;
    let mut out = Vec::new();
    for row in rows::query_rows(conn, &sql, vec![]).await? {
        let mut note = Map::new();
        count_row(&row, &mut note);
        let segment = joined_segment(&row).map(|segment| {
            Value::Object(segments::to_json(
                user_data.as_deref(),
                segments::MODEL.to_json(&segment),
            ))
        });
        note.insert("segment".into(), segment.unwrap_or(Value::Null));
        out.push(Value::Object(note));
    }
    Ok(Value::Array(out))
}

async fn group_by_segment(
    _backend: &Backend,
    conn: &Connection,
    target_id: &Value,
    target_type: &Value,
) -> IpcResult {
    let sql = "SELECT n.`target_id` AS `target_id`, n.`target_type` AS `target_type`, COUNT(n.`id`) AS `count`, \
               s.`id` AS `s_id`, s.`segment_index` AS `s_segment_index` \
               FROM `notes` AS n LEFT OUTER JOIN `segments` AS s ON n.`target_id` = s.`id` \
               WHERE s.`target_id` = ?1 AND s.`target_type` = ?2 \
               GROUP BY n.`target_id`, n.`target_type` ORDER BY n.`target_id`";
    let params = vec![
        rows::encode(target_id, Kind::Text),
        rows::encode(target_type, Kind::Text),
    ];
    let mut out = Vec::new();
    for row in rows::query_rows(conn, sql, params).await? {
        let mut note = Map::new();
        count_row(&row, &mut note);
        let mut segment = Map::new();
        for (name, value) in &row {
            match (name.as_str(), value) {
                ("s_id", turso::Value::Text(id)) => segment.insert("id".into(), id.clone().into()),
                ("s_segment_index", turso::Value::Integer(index)) => {
                    segment.insert("segmentIndex".into(), (*index).into())
                }
                _ => None,
            };
        }
        note.insert("segment".into(), Value::Object(segment));
        out.push(Value::Object(note));
    }
    Ok(Value::Array(out))
}
