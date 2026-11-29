//! `LearningStorage` of `src/main/learning/storage.ts` over the models of
//! `src/main/db/learning-models.ts`: profile-scoped lessons, maps, revisions, layouts,
//! asset slots, generated assets and practice attempts. Errors are the storage codes.

use super::canonical::payload_hash;
use super::contract::{self, js_trim, utf16_len};
use crate::backend::Connected;
use crate::commands::sequelize::{self, col, now_iso};
use crate::db::query::Find;
use crate::db::rows::{Kind, Model};
use serde_json::{Map, Value, json};
use turso::Connection;

pub type Row = Map<String, Value>;

const fn identity_columns() -> [crate::db::rows::Column; 4] {
    [
        col("id", "id", Kind::Text),
        col("profileId", "profile_id", Kind::Text),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ]
}

macro_rules! learning_model {
    ($name:ident, $table:literal, [$($column:expr),* $(,)?]) => {
        pub const $name: Model = Model {
            table: $table,
            columns: &{
                let [id, profile, created, updated] = identity_columns();
                [id, profile, created, updated, $($column),*]
            },
        };
    };
}

learning_model!(
    LESSON,
    "learning_lessons",
    [
        col("title", "title", Kind::Text),
        col("activeRevisionId", "active_revision_id", Kind::Text),
    ]
);
learning_model!(
    LESSON_REVISION,
    "lesson_revisions",
    [
        col("lessonId", "lesson_id", Kind::Text),
        col("number", "number", Kind::Integer),
        col("brief", "brief", Kind::Json),
        col("content", "content", Kind::Json),
        col("status", "status", Kind::Text),
        col("validation", "validation", Kind::Json),
        col("provenance", "provenance", Kind::Json),
        col("sourceHash", "source_hash", Kind::Text),
    ]
);
learning_model!(
    MAP,
    "learning_maps",
    [
        col("title", "title", Kind::Text),
        col("lessonRevisionId", "lesson_revision_id", Kind::Text),
        col("activeRevisionId", "active_revision_id", Kind::Text),
    ]
);
learning_model!(
    MAP_REVISION,
    "learning_map_revisions",
    [
        col("mapId", "map_id", Kind::Text),
        col("number", "number", Kind::Integer),
        col("brief", "brief", Kind::Json),
        col("content", "content", Kind::Json),
        col("status", "status", Kind::Text),
        col("provenance", "provenance", Kind::Json),
    ]
);
learning_model!(
    MAP_LAYOUT,
    "learning_map_layouts",
    [
        col("mapRevisionId", "map_revision_id", Kind::Text),
        col("positions", "positions", Kind::Json),
    ]
);
learning_model!(
    ASSET_SLOT,
    "asset_slots",
    [
        col("lessonRevisionId", "lesson_revision_id", Kind::Text),
        col("mapRevisionId", "map_revision_id", Kind::Text),
        col("sourceType", "source_type", Kind::Text),
        col("sourceId", "source_id", Kind::Text),
        col("kind", "kind", Kind::Text),
        col("sourceHash", "source_hash", Kind::Text),
        col("slotKey", "slot_key", Kind::Text),
        col("selectedAssetId", "selected_asset_id", Kind::Text),
    ]
);
learning_model!(
    GENERATED_ASSET,
    "generated_assets",
    [
        col("slotId", "slot_id", Kind::Text),
        col("relativePath", "relative_path", Kind::Text),
        col("kind", "kind", Kind::Text),
        col("mimeType", "mime_type", Kind::Text),
        col("sha256", "sha256", Kind::Text),
        col("sizeBytes", "size_bytes", Kind::Integer),
        col("width", "width", Kind::Integer),
        col("height", "height", Kind::Integer),
        col("durationMs", "duration_ms", Kind::Integer),
        col("provenance", "provenance", Kind::Json),
    ]
);
learning_model!(
    GENERATION_JOB,
    "generation_jobs",
    [
        col("resourceType", "resource_type", Kind::Text),
        col("resourceId", "resource_id", Kind::Text),
        col("revisionId", "revision_id", Kind::Text),
        col("requestKey", "request_key", Kind::Text),
        col("state", "state", Kind::Text),
        col("metadata", "metadata", Kind::Json),
    ]
);
learning_model!(
    GENERATION_STAGE,
    "generation_stages",
    [
        col("jobId", "job_id", Kind::Text),
        col("key", "key", Kind::Text),
        col("kind", "kind", Kind::Text),
        col("slotId", "slot_id", Kind::Text),
        col("state", "state", Kind::Text),
        col("activeAttemptId", "active_attempt_id", Kind::Text),
        col("expectedRevisionId", "expected_revision_id", Kind::Text),
        col("committedHash", "committed_hash", Kind::Text),
    ]
);
learning_model!(
    STAGE_ATTEMPT,
    "stage_attempts",
    [
        col("stageId", "stage_id", Kind::Text),
        col("ordinal", "ordinal", Kind::Integer),
        col("state", "state", Kind::Text),
        col("provider", "provider", Kind::Text),
        col("providerSessionId", "provider_session_id", Kind::Text),
        col("providerItemIds", "provider_item_ids", Kind::Json),
        col("errorCode", "error_code", Kind::Text),
        col("startedAt", "started_at", Kind::Date),
        col("finishedAt", "finished_at", Kind::Date),
        col("metadata", "metadata", Kind::Json),
    ]
);
learning_model!(
    PRACTICE_ATTEMPT,
    "practice_attempts",
    [
        col("lessonRevisionId", "lesson_revision_id", Kind::Text),
        col("questionId", "question_id", Kind::Text),
        col("targetIds", "target_ids", Kind::Json),
        col("kind", "kind", Kind::Text),
        col("answer", "answer", Kind::Json),
        col("result", "result", Kind::Json),
        col("recordingAssetId", "recording_asset_id", Kind::Text),
    ]
);

const MAX_LAYOUT_POSITIONS: usize = 40;
pub const BUSY_JOB_STATES: [&str; 7] = [
    "queued",
    "running",
    "partial",
    "interrupted",
    "awaiting_retry",
    "reconciling",
    "cancelling",
];

pub fn fail<T>(code: &str) -> Result<T, String> {
    Err(code.to_string())
}

pub fn new_id() -> Value {
    Value::String(uuid::Uuid::new_v4().to_string())
}

pub fn str_of<'a>(row: &'a Row, attr: &str) -> Option<&'a str> {
    row.get(attr).and_then(Value::as_str)
}

/// A profile-scoped query: `where: { ...filters, profileId }`. An array value is `Op.in`.
pub fn scoped(c: &Connected, model: &Model, filters: &[(&str, Value)]) -> Result<Find, String> {
    let filter: Row = filters
        .iter()
        .map(|(attr, value)| (attr.to_string(), value.clone()))
        .collect();
    Find::default()
        .eq(model, "profileId", &json!(c.profile_id))?
        .where_object(model, Some(&Value::Object(filter)))
}

/// `order: [[attr, direction]]`; equal keys keep insertion order, as SQLite's table scan does.
pub fn ordered(mut find: Find, model: &Model, order: &[(&str, &str)]) -> Result<Find, String> {
    for (attr, direction) in order {
        find = find.order_by(model, attr, direction)?;
    }
    find.order.push("rowid ASC".into());
    Ok(find)
}

pub async fn find_one(
    conn: &Connection,
    c: &Connected,
    model: &Model,
    filters: &[(&str, Value)],
) -> Result<Option<Row>, String> {
    Ok(scoped(c, model, filters)?
        .first(conn, model)
        .await?
        .map(|row| model.to_json(&row)))
}

pub async fn find_all(
    conn: &Connection,
    c: &Connected,
    model: &Model,
    filters: &[(&str, Value)],
    order: &[(&str, &str)],
) -> Result<Vec<Row>, String> {
    Ok(ordered(scoped(c, model, filters)?, model, order)?
        .all(conn, model)
        .await?
        .iter()
        .map(|row| model.to_json(row))
        .collect())
}

/// `Model.create`: the given attributes plus timestamps, which is also the created `toJSON()`.
pub async fn create(conn: &Connection, model: &Model, mut values: Row) -> Result<Row, String> {
    let now = now_iso();
    values.insert("createdAt".into(), json!(now));
    values.insert("updatedAt".into(), json!(now));
    sequelize::insert(conn, model, &values).await?;
    Ok(values)
}

/// `instance.update(values)`: saves only changed attributes, and bumps `updatedAt` when any changed.
pub async fn update(
    conn: &Connection,
    model: &Model,
    row: &mut Row,
    changes: Row,
) -> Result<(), String> {
    let mut changed: Row = changes
        .into_iter()
        .filter(|(attr, value)| sequelize::changed(row.get(attr), value))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    changed.insert("updatedAt".into(), json!(now_iso()));
    sequelize::update(conn, model, &row["id"], &changed).await?;
    row.extend(changed);
    Ok(())
}

/// `Model.update(values, { where })` (with `updatedAt`), for rows already selected by id.
pub async fn update_where(
    conn: &Connection,
    model: &Model,
    find: Find,
    changes: &Row,
) -> Result<(), String> {
    let mut changes = changes.clone();
    changes.insert("updatedAt".into(), json!(now_iso()));
    let sets: Vec<String> = model
        .columns
        .iter()
        .filter(|column| changes.contains_key(column.attr))
        .map(|column| format!("`{}` = ?", column.column))
        .collect();
    let mut params: Vec<turso::Value> = model
        .columns
        .iter()
        .filter_map(|column| {
            changes
                .get(column.attr)
                .map(|value| crate::db::rows::encode(value, column.kind))
        })
        .collect();
    params.extend(find.params);
    let sql = format!(
        "UPDATE `{}` SET {} WHERE {}",
        model.table,
        sets.join(", "),
        find.clauses.join(" AND ")
    );
    crate::db::rows::execute(conn, &sql, params)
        .await
        .map(|_| ())
}

pub async fn destroy(conn: &Connection, model: &Model, find: Find) -> Result<(), String> {
    let sql = format!(
        "DELETE FROM `{}` WHERE {}",
        model.table,
        find.clauses.join(" AND ")
    );
    crate::db::rows::execute(conn, &sql, find.params)
        .await
        .map(|_| ())
}

pub fn ids(rows: &[Row]) -> Vec<Value> {
    rows.iter()
        .filter_map(|row| row.get("id").filter(|id| id.is_string()).cloned())
        .collect()
}

/// A `json!` object literal as a row.
pub fn to_row(value: Value) -> Row {
    match value {
        Value::Object(map) => map,
        _ => Row::new(),
    }
}

fn assert_title(value: Option<&Value>) -> Result<String, String> {
    let Some(Value::String(text)) = value else {
        return fail("invalid_content");
    };
    let title = js_trim(text);
    let length = utf16_len(title);
    if length == 0 || length > 200 {
        return fail("invalid_content");
    }
    Ok(title.to_string())
}

fn assert_resource_id(value: Option<&Value>) -> Result<Value, String> {
    match value {
        Some(id) if contract::is_resource_id(id) => Ok(id.clone()),
        _ => fail("invalid_id"),
    }
}

fn assert_brief(value: Option<&Value>) -> Result<Value, String> {
    let brief = value.cloned().unwrap_or(Value::Null);
    if !contract::lesson_brief(&brief) {
        return fail("invalid_content");
    }
    let mut seen = Vec::new();
    for target in brief["targets"].as_array().into_iter().flatten() {
        if seen.contains(&&target["id"]) {
            return fail("invalid_content");
        }
        seen.push(&target["id"]);
    }
    Ok(brief)
}

fn assert_graph(value: &Value) -> Result<(), String> {
    if contract::validate_mindmap_graph(value).is_empty() {
        Ok(())
    } else {
        fail("invalid_content")
    }
}

fn assert_map_brief(value: &Value) -> Result<(), String> {
    if contract::map_brief(value) {
        Ok(())
    } else {
        fail("invalid_content")
    }
}

/// `mapGroupAssetSource`: the group and the nodes it names, in group order.
pub fn map_group_asset_source(graph: &Value, group: &Value) -> Value {
    let nodes: Vec<Value> = group["nodeIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| {
            graph["nodes"]
                .as_array()?
                .iter()
                .find(|node| node["id"] == *id)
                .cloned()
        })
        .collect();
    json!({ "group": group, "nodes": nodes })
}

pub async fn list_lessons(c: &Connected) -> Result<Vec<Row>, String> {
    let conn = c.db.conn()?;
    find_all(&conn, c, &LESSON, &[], &[("createdAt", "ASC")]).await
}

pub async fn list_maps(c: &Connected) -> Result<Vec<Row>, String> {
    let conn = c.db.conn()?;
    find_all(&conn, c, &MAP, &[], &[("createdAt", "ASC")]).await
}

pub async fn create_lesson(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let brief = assert_brief(input.get("brief"))?;
            let title = match input.get("title") {
                None => {
                    let topic = brief["topic"].as_str().map(js_trim).unwrap_or_default();
                    let fallback = if topic.is_empty() {
                        brief["targets"][0]["term"]
                            .as_str()
                            .filter(|term| !term.is_empty())
                            .unwrap_or("Untitled lesson")
                    } else {
                        topic
                    };
                    assert_title(Some(&json!(fallback)))?
                }
                title => assert_title(title)?,
            };
            let (lesson_id, revision_id) = (new_id(), new_id());
            let lesson = create(
                conn,
                &LESSON,
                to_row(json!({
                    "id": lesson_id, "profileId": c.profile_id, "title": title,
                    "activeRevisionId": revision_id,
                })),
            )
            .await?;
            let revision = create(
                conn,
                &LESSON_REVISION,
                to_row(json!({
                    "id": revision_id, "profileId": c.profile_id, "lessonId": lesson_id,
                    "number": 1, "brief": brief, "content": null, "status": "draft",
                    "validation": [], "provenance": {}, "sourceHash": null,
                })),
            )
            .await?;
            Ok(json!({ "lesson": lesson, "revision": revision }))
        })
        .await
}

pub async fn create_map(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let title = assert_title(input.get("title"))?;
            let lesson_revision_id = match input.get("lessonRevisionId") {
                None => Value::Null,
                id => assert_resource_id(id)?,
            };
            let mut linked_level = None;
            if !lesson_revision_id.is_null() {
                let Some(revision) = find_one(
                    conn,
                    c,
                    &LESSON_REVISION,
                    &[("id", lesson_revision_id.clone())],
                )
                .await?
                else {
                    return fail("learning_not_found");
                };
                if contract::lesson_brief(&revision["brief"]) {
                    linked_level = Some(revision["brief"]["level"].clone());
                }
            }
            let brief = json!({
                "level": input.get("level").cloned().or(linked_level).unwrap_or(json!("A2")),
                "illustrations": input.get("illustrations").cloned().unwrap_or(json!(false)),
            });
            assert_map_brief(&brief)?;
            let (map_id, revision_id) = (new_id(), new_id());
            let map = create(
                conn,
                &MAP,
                to_row(json!({
                    "id": map_id, "profileId": c.profile_id, "title": title,
                    "lessonRevisionId": lesson_revision_id, "activeRevisionId": revision_id,
                })),
            )
            .await?;
            let revision = create(
                conn,
                &MAP_REVISION,
                to_row(json!({
                    "id": revision_id, "profileId": c.profile_id, "mapId": map_id, "number": 1,
                    "brief": brief, "content": null, "status": "draft", "provenance": {},
                })),
            )
            .await?;
            Ok(json!({ "map": map, "revision": revision }))
        })
        .await
}

pub async fn get_lesson(c: &Connected, id: &Value) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let lesson_id = assert_resource_id(Some(id))?;
            let Some(lesson) = find_one(conn, c, &LESSON, &[("id", lesson_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            let revisions = find_all(
                conn,
                c,
                &LESSON_REVISION,
                &[("lessonId", lesson_id)],
                &[("number", "ASC")],
            )
            .await?;
            let revision_ids = ids(&revisions);
            let created = [("createdAt", "ASC")];
            let in_revisions = [("lessonRevisionId", Value::Array(revision_ids.clone()))];
            let slots = if revision_ids.is_empty() {
                Vec::new()
            } else {
                find_all(conn, c, &ASSET_SLOT, &in_revisions, &created).await?
            };
            let slot_ids = ids(&slots);
            let assets = if slot_ids.is_empty() {
                Vec::new()
            } else {
                let in_slots = [("slotId", Value::Array(slot_ids))];
                find_all(conn, c, &GENERATED_ASSET, &in_slots, &created).await?
            };
            let practice_attempts = if revision_ids.is_empty() {
                Vec::new()
            } else {
                find_all(conn, c, &PRACTICE_ATTEMPT, &in_revisions, &created).await?
            };
            Ok(json!({
                "lesson": lesson, "revisions": revisions, "slots": slots, "assets": assets,
                "practiceAttempts": practice_attempts,
            }))
        })
        .await
}

pub async fn get_map(c: &Connected, id: &Value) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let map_id = assert_resource_id(Some(id))?;
            let Some(map) = find_one(conn, c, &MAP, &[("id", map_id.clone())]).await? else {
                return fail("learning_not_found");
            };
            let revisions = find_all(
                conn,
                c,
                &MAP_REVISION,
                &[("mapId", map_id)],
                &[("number", "ASC")],
            )
            .await?;
            let revision_ids = ids(&revisions);
            let created = [("createdAt", "ASC")];
            let in_revisions = [("mapRevisionId", Value::Array(revision_ids.clone()))];
            let (layouts, slots) = if revision_ids.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                (
                    find_all(conn, c, &MAP_LAYOUT, &in_revisions, &created).await?,
                    find_all(conn, c, &ASSET_SLOT, &in_revisions, &created).await?,
                )
            };
            let slot_ids = ids(&slots);
            let assets = if slot_ids.is_empty() {
                Vec::new()
            } else {
                let in_slots = [("slotId", Value::Array(slot_ids))];
                find_all(conn, c, &GENERATED_ASSET, &in_slots, &created).await?
            };
            Ok(json!({
                "map": map, "revisions": revisions, "layouts": layouts, "slots": slots,
                "assets": assets,
            }))
        })
        .await
}

/// The active revision when the resource names one, else the highest-numbered revision.
fn current_revision_id(resource: &Row, revisions_desc: &[Row]) -> Option<Value> {
    match resource.get("activeRevisionId") {
        Some(id @ Value::String(_)) => Some(id.clone()),
        _ => revisions_desc
            .first()
            .and_then(|row| row.get("id").cloned()),
    }
}

fn next_number(revisions_desc: &[Row]) -> i64 {
    revisions_desc
        .first()
        .and_then(|row| row.get("number"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
        + 1
}

async fn create_slot(
    conn: &Connection,
    c: &Connected,
    revision: (&str, &Value),
    source: (&str, &str, &Value),
    source_hash: String,
) -> Result<(), String> {
    let (revision_attr, revision_id) = revision;
    let (source_type, kind, source) = source;
    let rid = revision_id.as_str().unwrap_or_default();
    let sid = source["id"].as_str().unwrap_or_default();
    let mut values = to_row(json!({
        "id": new_id(), "profileId": c.profile_id, "lessonRevisionId": null,
        "mapRevisionId": null, "sourceType": source_type, "sourceId": source["id"], "kind": kind,
        "sourceHash": source_hash, "slotKey": format!("{rid}:{kind}:{sid}"),
    }));
    values.insert(revision_attr.into(), revision_id.clone());
    create(conn, &ASSET_SLOT, values).await.map(|_| ())
}

pub async fn revise_lesson(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let lesson_id = assert_resource_id(input.get("lessonId"))?;
            let expected = assert_resource_id(input.get("expectedRevisionId"))?;
            let brief = assert_brief(input.get("brief"))?;
            let content = input.get("content").cloned().unwrap_or(Value::Null);
            if !contract::validate_lesson_draft(&content, &brief).is_empty() {
                return fail("invalid_content");
            }
            let evaluation = contract::evaluate_lesson_draft(&content, &brief);
            if !evaluation.ok() {
                return fail("invalid_content");
            }
            let Some(mut lesson) = find_one(conn, c, &LESSON, &[("id", lesson_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            let revisions = find_all(
                conn,
                c,
                &LESSON_REVISION,
                &[("lessonId", lesson_id.clone())],
                &[("number", "DESC")],
            )
            .await?;
            if current_revision_id(&lesson, &revisions).as_ref() != Some(&expected) {
                return fail("learning_revision_conflict");
            }
            let revision_id = new_id();
            let revision = create(
                conn,
                &LESSON_REVISION,
                to_row(json!({
                    "id": revision_id, "profileId": c.profile_id, "lessonId": lesson_id,
                    "number": next_number(&revisions), "brief": brief, "content": content,
                    "status": "ready", "validation": evaluation.warnings,
                    "provenance": {"source": "user_edit"}, "sourceHash": payload_hash(&content)?,
                })),
            )
            .await?;
            update(
                conn,
                &LESSON,
                &mut lesson,
                to_row(json!({"activeRevisionId": revision_id, "title": content["title"]})),
            )
            .await?;
            let revision_ref = ("lessonRevisionId", &revision_id);
            for scene in content["scenes"].as_array().into_iter().flatten() {
                let hash = payload_hash(scene)?;
                create_slot(conn, c, revision_ref, ("scene", "image", scene), hash).await?;
            }
            if brief["audio"] == true {
                for section in content["sections"].as_array().into_iter().flatten() {
                    let hash = payload_hash(section)?;
                    create_slot(conn, c, revision_ref, ("section", "audio", section), hash).await?;
                }
            }
            Ok(json!({ "lesson": lesson, "revision": revision }))
        })
        .await
}

pub async fn revise_map(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let map_id = assert_resource_id(input.get("mapId"))?;
            let expected = assert_resource_id(input.get("expectedRevisionId"))?;
            let content = input.get("content").cloned().unwrap_or(Value::Null);
            assert_graph(&content)?;
            let Some(mut map) = find_one(conn, c, &MAP, &[("id", map_id.clone())]).await? else {
                return fail("learning_not_found");
            };
            let revisions = find_all(
                conn,
                c,
                &MAP_REVISION,
                &[("mapId", map_id.clone())],
                &[("number", "DESC")],
            )
            .await?;
            let current = current_revision_id(&map, &revisions);
            if current.as_ref() != Some(&expected) {
                return fail("learning_revision_conflict");
            }
            let Some(current) = revisions
                .iter()
                .find(|row| Some(&row["id"]) == current.as_ref())
            else {
                return fail("learning_not_found");
            };
            let brief = current["brief"].clone();
            assert_map_brief(&brief)?;
            let revision_id = new_id();
            let revision = create(
                conn,
                &MAP_REVISION,
                to_row(json!({
                    "id": revision_id, "profileId": c.profile_id, "mapId": map_id,
                    "number": next_number(&revisions), "brief": brief, "content": content,
                    "status": "ready", "provenance": {},
                })),
            )
            .await?;
            update(
                conn,
                &MAP,
                &mut map,
                to_row(json!({"activeRevisionId": revision_id})),
            )
            .await?;
            if brief["illustrations"] == true {
                for group in content["studyGroups"].as_array().into_iter().flatten() {
                    if group.get("illustration").is_none() {
                        continue;
                    }
                    let hash = payload_hash(&map_group_asset_source(&content, group))?;
                    let revision_ref = ("mapRevisionId", &revision_id);
                    create_slot(conn, c, revision_ref, ("group", "image", group), hash).await?;
                }
            }
            Ok(json!({ "map": map, "revision": revision }))
        })
        .await
}

/// `assertPositions`: at most 40 finite positions with distinct content IDs, sorted by ID.
fn assert_positions(value: Option<&Value>) -> Result<Vec<Value>, String> {
    let Some(Value::Array(items)) = value else {
        return fail("invalid_layout");
    };
    if items.len() > MAX_LAYOUT_POSITIONS {
        return fail("invalid_layout");
    }
    let mut positions: Vec<Value> = Vec::new();
    for item in items {
        let Value::Object(position) = item else {
            return fail("invalid_layout");
        };
        let id = position.get("id").cloned().unwrap_or(Value::Null);
        if !contract::is_content_id(&id) {
            return fail("invalid_reference");
        }
        if positions.iter().any(|existing| existing["id"] == id) {
            return fail("invalid_layout");
        }
        let finite = |key: &str| position.get(key).filter(|value| value.is_number()).cloned();
        let (Some(x), Some(y)) = (finite("x"), finite("y")) else {
            return fail("invalid_layout");
        };
        positions.push(json!({ "id": id, "x": x, "y": y }));
    }
    // Content IDs are ASCII, so byte order is JavaScript's `<` order.
    positions.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(positions)
}

pub async fn save_map_layout(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let revision_id = assert_resource_id(input.get("mapRevisionId"))?;
            let positions = assert_positions(input.get("positions"))?;
            let Some(revision) =
                find_one(conn, c, &MAP_REVISION, &[("id", revision_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            assert_graph(&revision["content"])?;
            let known: Vec<&Value> = revision["content"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|node| &node["id"])
                .collect();
            if positions
                .iter()
                .any(|position| !known.contains(&&position["id"]))
            {
                return fail("invalid_reference");
            }
            let filter = [("mapRevisionId", revision_id.clone())];
            let layout = match find_one(conn, c, &MAP_LAYOUT, &filter).await? {
                Some(mut layout) => {
                    let changes = to_row(json!({ "positions": positions }));
                    update(conn, &MAP_LAYOUT, &mut layout, changes).await?;
                    layout
                }
                None => {
                    create(
                        conn,
                        &MAP_LAYOUT,
                        to_row(json!({
                            "id": new_id(), "profileId": c.profile_id,
                            "mapRevisionId": revision_id, "positions": positions,
                        })),
                    )
                    .await?
                }
            };
            Ok(Value::Object(layout))
        })
        .await
}

pub async fn select_asset(c: &Connected, input: &Row) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let slot_id = assert_resource_id(input.get("slotId"))?;
            let asset_id = assert_resource_id(input.get("assetId"))?;
            let Some(mut slot) = find_one(conn, c, &ASSET_SLOT, &[("id", slot_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            let asset = find_one(conn, c, &GENERATED_ASSET, &[("id", asset_id.clone())]).await?;
            if !asset
                .is_some_and(|asset| asset["slotId"] == slot_id && asset["kind"] == slot["kind"])
            {
                return fail("invalid_reference");
            }
            let (model, revision_id) = match (&slot["lessonRevisionId"], &slot["mapRevisionId"]) {
                (Value::String(_), Value::String(_)) | (Value::Null, Value::Null) => {
                    return fail("invalid_reference");
                }
                (Value::String(_), _) => (&LESSON_REVISION, slot["lessonRevisionId"].clone()),
                (_, Value::String(_)) => (&MAP_REVISION, slot["mapRevisionId"].clone()),
                _ => return fail("invalid_reference"),
            };
            if find_one(conn, c, model, &[("id", revision_id)])
                .await?
                .is_none()
            {
                return fail("invalid_reference");
            }
            let changes = to_row(json!({ "selectedAssetId": asset_id }));
            update(conn, &ASSET_SLOT, &mut slot, changes).await?;
            Ok(Value::Object(slot))
        })
        .await
}

/// `deleteJobs`: refuses while a job or stage is busy or an attempt still has provider cleanup.
async fn delete_jobs(
    conn: &Connection,
    c: &Connected,
    resource: (&str, &Value),
    revision_ids: &[Value],
) -> Result<(), String> {
    let (resource_type, resource_id) = resource;
    let mut find = scoped(c, &GENERATION_JOB, &[])?;
    let mut params = vec![
        crate::db::rows::encode(&json!(resource_type), Kind::Text),
        crate::db::rows::encode(resource_id, Kind::Text),
    ];
    let mut clause = "(`resource_type` = ? AND `resource_id` = ?)".to_string();
    if !revision_ids.is_empty() {
        clause = format!(
            "({clause} OR `revision_id` IN ({}))",
            vec!["?"; revision_ids.len()].join(", ")
        );
        params.extend(
            revision_ids
                .iter()
                .map(|id| crate::db::rows::encode(id, Kind::Text)),
        );
    }
    find.clauses.push(clause);
    find.params.extend(params);
    let jobs: Vec<Row> = find
        .all(conn, &GENERATION_JOB)
        .await?
        .iter()
        .map(|row| GENERATION_JOB.to_json(row))
        .collect();
    let busy = |row: &Row| BUSY_JOB_STATES.contains(&str_of(row, "state").unwrap_or_default());
    if jobs.iter().any(busy) {
        return fail("resource_busy");
    }
    let job_ids = ids(&jobs);
    if job_ids.is_empty() {
        return Ok(());
    }
    let stages = find_all(
        conn,
        c,
        &GENERATION_STAGE,
        &[("jobId", Value::Array(job_ids.clone()))],
        &[],
    )
    .await?;
    if stages.iter().any(busy) {
        return fail("resource_busy");
    }
    let stage_ids = ids(&stages);
    if !stage_ids.is_empty() {
        let in_stages = [("stageId", Value::Array(stage_ids.clone()))];
        let attempts = find_all(conn, c, &STAGE_ATTEMPT, &in_stages, &[]).await?;
        let tracked = attempts.iter().any(|attempt| {
            c.learning
                .generation
                .is_attempt_tracked(str_of(attempt, "id").unwrap_or_default())
        });
        if tracked {
            return fail("resource_busy");
        }
        destroy(conn, &STAGE_ATTEMPT, scoped(c, &STAGE_ATTEMPT, &in_stages)?).await?;
        let by_id = [("id", Value::Array(stage_ids))];
        destroy(
            conn,
            &GENERATION_STAGE,
            scoped(c, &GENERATION_STAGE, &by_id)?,
        )
        .await?;
    }
    let by_id = [("id", Value::Array(job_ids))];
    destroy(conn, &GENERATION_JOB, scoped(c, &GENERATION_JOB, &by_id)?).await
}

/// `deleteSlotsAndAssets`: the relative paths of the removed assets' files.
async fn delete_slots_and_assets(
    conn: &Connection,
    c: &Connected,
    slots: &[Row],
    deleted_revision_ids: &[Value],
) -> Result<Vec<String>, String> {
    let slot_ids = ids(slots);
    if slot_ids.is_empty() {
        return Ok(Vec::new());
    }
    let in_slots = Value::Array(slot_ids.clone());
    let assets = find_all(conn, c, &GENERATED_ASSET, &[("slotId", in_slots)], &[]).await?;
    let asset_ids = ids(&assets);
    if !asset_ids.is_empty() {
        let mut external = scoped(
            c,
            &ASSET_SLOT,
            &[("selectedAssetId", Value::Array(asset_ids.clone()))],
        )?;
        not_in(&mut external, "id", &slot_ids);
        if !external.all(conn, &ASSET_SLOT).await?.is_empty() {
            return fail("invalid_reference");
        }
        let mut practice = scoped(
            c,
            &PRACTICE_ATTEMPT,
            &[("recordingAssetId", Value::Array(asset_ids.clone()))],
        )?;
        not_in(&mut practice, "lesson_revision_id", deleted_revision_ids);
        if !practice.all(conn, &PRACTICE_ATTEMPT).await?.is_empty() {
            return fail("invalid_reference");
        }
    }
    let removed_paths = assets
        .iter()
        .filter(|asset| asset["slotId"].is_string() && asset["id"].is_string())
        .filter_map(|asset| str_of(asset, "relativePath").map(str::to_string))
        .collect();
    let removable: Vec<Value> = ids(&assets
        .iter()
        .filter(|asset| asset["slotId"].is_string())
        .cloned()
        .collect::<Vec<_>>());
    if !removable.is_empty() {
        let by_id = [("id", Value::Array(removable))];
        destroy(conn, &GENERATED_ASSET, scoped(c, &GENERATED_ASSET, &by_id)?).await?;
    }
    let by_id = [("id", Value::Array(slot_ids))];
    destroy(conn, &ASSET_SLOT, scoped(c, &ASSET_SLOT, &by_id)?).await?;
    Ok(removed_paths)
}

/// `Op.notIn`; an empty list adds nothing, as Sequelize's `NOT IN (NULL)` would match nothing.
fn not_in(find: &mut Find, column: &str, values: &[Value]) {
    if values.is_empty() {
        return;
    }
    find.clauses.push(format!(
        "`{column}` NOT IN ({})",
        vec!["?"; values.len()].join(", ")
    ));
    find.params.extend(
        values
            .iter()
            .map(|value| crate::db::rows::encode(value, Kind::Text)),
    );
}

pub async fn delete_lesson(c: &Connected, id: &Value) -> Result<Vec<String>, String> {
    c.learning
        .write(&c.db, async |conn| {
            let lesson_id = assert_resource_id(Some(id))?;
            if find_one(conn, c, &LESSON, &[("id", lesson_id.clone())])
                .await?
                .is_none()
            {
                return fail("learning_not_found");
            }
            let revisions = find_all(
                conn,
                c,
                &LESSON_REVISION,
                &[("lessonId", lesson_id.clone())],
                &[("number", "ASC")],
            )
            .await?;
            let revision_ids = ids(&revisions);
            delete_jobs(conn, c, ("lesson", &lesson_id), &revision_ids).await?;
            let in_revisions = [("lessonRevisionId", Value::Array(revision_ids.clone()))];
            let (linked_maps, slots) = if revision_ids.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                (
                    find_all(conn, c, &MAP, &in_revisions, &[]).await?,
                    find_all(conn, c, &ASSET_SLOT, &in_revisions, &[]).await?,
                )
            };
            let removed = delete_slots_and_assets(conn, c, &slots, &revision_ids).await?;
            if !revision_ids.is_empty() {
                let practice = scoped(c, &PRACTICE_ATTEMPT, &in_revisions)?;
                destroy(conn, &PRACTICE_ATTEMPT, practice).await?;
            }
            for mut map in linked_maps {
                let changes = to_row(json!({ "lessonRevisionId": null }));
                update(conn, &MAP, &mut map, changes).await?;
            }
            if !revision_ids.is_empty() {
                let by_id = [("id", Value::Array(revision_ids))];
                destroy(conn, &LESSON_REVISION, scoped(c, &LESSON_REVISION, &by_id)?).await?;
            }
            destroy(conn, &LESSON, scoped(c, &LESSON, &[("id", lesson_id)])?).await?;
            Ok(removed)
        })
        .await
}

pub async fn delete_map(c: &Connected, id: &Value) -> Result<Vec<String>, String> {
    c.learning
        .write(&c.db, async |conn| {
            let map_id = assert_resource_id(Some(id))?;
            if find_one(conn, c, &MAP, &[("id", map_id.clone())])
                .await?
                .is_none()
            {
                return fail("learning_not_found");
            }
            let revisions = find_all(
                conn,
                c,
                &MAP_REVISION,
                &[("mapId", map_id.clone())],
                &[("number", "ASC")],
            )
            .await?;
            let revision_ids = ids(&revisions);
            delete_jobs(conn, c, ("map", &map_id), &revision_ids).await?;
            let in_revisions = [("mapRevisionId", Value::Array(revision_ids.clone()))];
            let slots = if revision_ids.is_empty() {
                Vec::new()
            } else {
                find_all(conn, c, &ASSET_SLOT, &in_revisions, &[]).await?
            };
            let removed = delete_slots_and_assets(conn, c, &slots, &[]).await?;
            if !revision_ids.is_empty() {
                destroy(conn, &MAP_LAYOUT, scoped(c, &MAP_LAYOUT, &in_revisions)?).await?;
                let by_id = [("id", Value::Array(revision_ids))];
                destroy(conn, &MAP_REVISION, scoped(c, &MAP_REVISION, &by_id)?).await?;
            }
            destroy(conn, &MAP, scoped(c, &MAP, &[("id", map_id)])?).await?;
            Ok(removed)
        })
        .await
}
