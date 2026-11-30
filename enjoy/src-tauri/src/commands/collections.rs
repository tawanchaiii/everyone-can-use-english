//! `collections` namespace (ADR-030): user-made, ordered groups of audios or videos.
//! Electron has no such handler; the tables are Rust-owned (`db/extensions.sql`).
//! Errors are stable codes the renderer maps to messages.

use super::media_records::{AUDIO, Media, VIDEO};
use super::sequelize::{self, col, find_by_pk, now_iso};
use crate::backend::Backend;
use crate::db::rows::{self, Kind, Model};
use crate::ipc::{IpcResult, json};
use serde_json::{Map, Value};
use turso::Connection;

pub const MODEL: Model = Model {
    table: "collections",
    columns: &[
        col("id", "id", Kind::Text),
        col("kind", "kind", Kind::Text),
        col("name", "name", Kind::Text),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const KIND_INVALID: &str = "collection_kind_invalid";
const NAME_REQUIRED: &str = "collection_name_required";
const NAME_TAKEN: &str = "collection_name_taken";
const NOT_FOUND: &str = "collection_not_found";
const TARGET_MISSING: &str = "collection_target_missing";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !channel.starts_with("collections-") {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    match channel {
        "collections-find-all" => find_all(&conn, arg(0)).await,
        "collections-create" => create(&conn, arg(0)).await,
        "collections-update" => rename(&conn, arg(0), arg(1)).await,
        "collections-destroy" => destroy(&conn, arg(0)).await,
        "collections-add-items" => add_items(&conn, arg(0), arg(1)).await,
        "collections-remove-items" => remove_items(&conn, arg(0), arg(1)).await,
        "collections-move-item" => move_item(&conn, arg(0), arg(1), arg(2)).await,
        "collections-for-target" => for_target(&conn, arg(0)).await,
        _ => Err(crate::ipc::not_ported(channel)),
    }
}

/// The model of a `"Audio"` or `"Video"` kind, parsed once at the boundary.
fn media_of(options: &Value) -> Result<&'static Media, String> {
    media_named(options.get("kind").and_then(Value::as_str))
}

fn media_named(kind: Option<&str>) -> Result<&'static Media, String> {
    match kind {
        Some("Audio") => Ok(&AUDIO),
        Some("Video") => Ok(&VIDEO),
        _ => Err(KIND_INVALID.into()),
    }
}

fn name_of(options: &Value) -> Result<String, String> {
    options
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .ok_or_else(|| NAME_REQUIRED.into())
}

fn ids_of(value: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.into());
        }
    }
    ids
}

fn text(id: &Value) -> turso::Value {
    rows::encode(id, Kind::Text)
}

/// The unique `(kind, name)` index is what enforces a free name.
fn taken(error: String) -> String {
    if error == "Validation error" {
        NAME_TAKEN.into()
    } else {
        error
    }
}

async fn get(conn: &Connection, id: &Value) -> Result<Map<String, Value>, String> {
    find_by_pk(conn, &MODEL, id)
        .await?
        .ok_or_else(|| NOT_FOUND.into())
}

/// The collection as the renderer sees it: its columns and `itemsCount`.
async fn view(conn: &Connection, mut collection: Map<String, Value>) -> IpcResult {
    let count = rows::query_scalar(
        conn,
        "SELECT count(*) FROM `collection_items` WHERE `collection_id` = ?",
        vec![text(&collection["id"])],
    )
    .await?
    .unwrap_or(Value::from(0));
    collection.insert("itemsCount".into(), count);
    json(collection)
}

async fn find_all(conn: &Connection, options: &Value) -> IpcResult {
    let kind = media_of(options)?.kind;
    let found = rows::query_rows(
        conn,
        &format!(
            "SELECT {} FROM `collections` WHERE `kind` = ? ORDER BY `name`",
            MODEL.select_list()
        ),
        vec![kind.into()],
    )
    .await?;
    let mut out = Vec::new();
    for row in found {
        out.push(view(conn, MODEL.to_json(&row)).await?);
    }
    json(out)
}

async fn create(conn: &Connection, options: &Value) -> IpcResult {
    let kind = media_of(options)?.kind;
    let name = name_of(options)?;
    let now = Value::from(now_iso());
    let collection = Map::from_iter([
        ("id".to_string(), uuid::Uuid::new_v4().to_string().into()),
        ("kind".to_string(), kind.into()),
        ("name".to_string(), name.into()),
        ("createdAt".to_string(), now.clone()),
        ("updatedAt".to_string(), now),
    ]);
    sequelize::insert(conn, &MODEL, &collection)
        .await
        .map_err(taken)?;
    view(conn, collection).await
}

async fn rename(conn: &Connection, id: &Value, options: &Value) -> IpcResult {
    let mut collection = get(conn, id).await?;
    let changes = Map::from_iter([
        ("name".to_string(), name_of(options)?.into()),
        ("updatedAt".to_string(), now_iso().into()),
    ]);
    sequelize::update(conn, &MODEL, id, &changes)
        .await
        .map_err(taken)?;
    collection.extend(changes);
    view(conn, collection).await
}

async fn destroy(conn: &Connection, id: &Value) -> IpcResult {
    get(conn, id).await?;
    for table in ["collection_items", "collections"] {
        let key = if table == "collections" {
            "id"
        } else {
            "collection_id"
        };
        rows::execute(
            conn,
            &format!("DELETE FROM `{table}` WHERE `{key}` = ?"),
            vec![text(id)],
        )
        .await?;
    }
    Ok(Value::Null)
}

/// Member ids in rank order.
async fn ordered(conn: &Connection, id: &Value) -> Result<Vec<String>, String> {
    rows::query_column(
        conn,
        "SELECT `target_id` FROM `collection_items` WHERE `collection_id` = ? ORDER BY `position`, `created_at`",
        vec![text(id)],
    )
    .await
}

/// Rewrite the ranks as 0..n-1 in the given order.
async fn write_order(conn: &Connection, id: &Value, order: &[String]) -> Result<(), String> {
    for (position, target) in order.iter().enumerate() {
        rows::execute(
            conn,
            "UPDATE `collection_items` SET `position` = ? WHERE `collection_id` = ? AND `target_id` = ?",
            vec![
                turso::Value::Integer(position as i64),
                text(id),
                target.as_str().into(),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn add_items(conn: &Connection, id: &Value, targets: &Value) -> IpcResult {
    let collection = get(conn, id).await?;
    let media = media_named(collection["kind"].as_str())?;
    let members = ordered(conn, id).await?;
    let mut fresh = Vec::new();
    for target in ids_of(targets) {
        if find_by_pk(conn, &media.model, &target.clone().into())
            .await?
            .is_none()
        {
            return Err(TARGET_MISSING.into());
        }
        if !members.contains(&target) {
            fresh.push(target);
        }
    }
    for (offset, target) in fresh.iter().enumerate() {
        rows::execute(
            conn,
            "INSERT INTO `collection_items` (`collection_id`, `target_id`, `position`, `created_at`) VALUES (?, ?, ?, ?)",
            vec![
                text(id),
                target.as_str().into(),
                turso::Value::Integer((members.len() + offset) as i64),
                rows::now_sqlite_date().into(),
            ],
        )
        .await?;
    }
    view(conn, collection).await
}

async fn remove_items(conn: &Connection, id: &Value, targets: &Value) -> IpcResult {
    let collection = get(conn, id).await?;
    for target in ids_of(targets) {
        rows::execute(
            conn,
            "DELETE FROM `collection_items` WHERE `collection_id` = ? AND `target_id` = ?",
            vec![text(id), target.into()],
        )
        .await?;
    }
    let order = ordered(conn, id).await?;
    write_order(conn, id, &order).await?;
    view(conn, collection).await
}

async fn move_item(conn: &Connection, id: &Value, target: &Value, to: &Value) -> IpcResult {
    let collection = get(conn, id).await?;
    let mut order = ordered(conn, id).await?;
    let from = order
        .iter()
        .position(|member| Some(member.as_str()) == target.as_str())
        .ok_or(TARGET_MISSING)?;
    let moved = order.remove(from);
    let to = to.as_i64().unwrap_or(0).clamp(0, order.len() as i64) as usize;
    order.insert(to, moved);
    write_order(conn, id, &order).await?;
    view(conn, collection).await
}

async fn for_target(conn: &Connection, options: &Value) -> IpcResult {
    let kind = media_of(options)?.kind;
    let ids = rows::query_column(
        conn,
        "SELECT i.`collection_id` FROM `collection_items` i JOIN `collections` c ON c.`id` = i.`collection_id` WHERE i.`target_id` = ? AND c.`kind` = ?",
        vec![
            text(options.get("targetId").unwrap_or(&Value::Null)),
            kind.into(),
        ],
    )
    .await?;
    json(ids)
}

/// A media row is gone: drop it from every collection and close the gap it leaves.
pub async fn forget_target(conn: &Connection, target_id: &Value) -> Result<(), String> {
    let affected = rows::query_column(
        conn,
        "SELECT `collection_id` FROM `collection_items` WHERE `target_id` = ?",
        vec![text(target_id)],
    )
    .await?;
    rows::execute(
        conn,
        "DELETE FROM `collection_items` WHERE `target_id` = ?",
        vec![text(target_id)],
    )
    .await?;
    for collection in affected {
        let id = Value::from(collection);
        let order = ordered(conn, &id).await?;
        write_order(conn, &id, &order).await?;
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use serde_json::json;

    struct Library {
        backend: Backend,
        _dir: tempfile::TempDir,
    }

    impl Library {
        async fn open() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let library = dir.path().join("EnjoyLibrary");
            std::fs::create_dir_all(&library).unwrap();
            let settings = crate::settings::SettingsStore::new(&dir.path().join("settings"));
            settings
                .set("library", json!(library.display().to_string()))
                .unwrap();
            settings
                .set("user", json!({"id": "local", "name": "Local"}))
                .unwrap();
            let backend = Backend::new(settings, dir.path().join("Documents"), Box::new(|_, _| {}));
            let library = Self { backend, _dir: dir };
            library.call("db-connect", vec![]).await.unwrap();
            library
        }

        async fn call(&self, channel: &str, args: Vec<Value>) -> IpcResult {
            crate::ipc::dispatch_backend(&self.backend, channel, &args)
                .await
                .unwrap()
        }

        /// A video or audio row, as the library would have stored it.
        async fn media(&self, table: &str, id: &str) {
            let conn = self.backend.connected().await.unwrap().db.conn().unwrap();
            let now = rows::now_sqlite_date();
            rows::execute(
                &conn,
                &format!("INSERT INTO `{table}` (`id`, `md5`, `name`, `metadata`, `created_at`, `updated_at`) VALUES (?, ?, ?, '{{\"duration\": 1}}', ?, ?)"),
                vec![id.into(), id.into(), id.into(), now.clone().into(), now.into()],
            )
            .await
            .unwrap();
        }

        async fn create(&self, kind: &str, name: &str) -> String {
            let made = self
                .call(
                    "collections-create",
                    vec![json!({"kind": kind, "name": name})],
                )
                .await
                .unwrap();
            made["id"].as_str().unwrap().to_string()
        }

        async fn members(&self, id: &str) -> Vec<String> {
            ordered(
                &self.backend.connected().await.unwrap().db.conn().unwrap(),
                &json!(id),
            )
            .await
            .unwrap()
        }

        async fn positions(&self, id: &str) -> Vec<i64> {
            let conn = self.backend.connected().await.unwrap().db.conn().unwrap();
            rows::query_rows(
                &conn,
                "SELECT `position` FROM `collection_items` WHERE `collection_id` = ? ORDER BY `position`",
                vec![id.into()],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| match row[0].1 {
                turso::Value::Integer(n) => n,
                _ => -1,
            })
            .collect()
        }
    }

    #[tokio::test]
    async fn names_are_required_and_unique_per_kind() {
        let lib = Library::open().await;
        let create = |kind: &'static str, name: &'static str| {
            lib.call(
                "collections-create",
                vec![json!({"kind": kind, "name": name})],
            )
        };
        let made = create("Video", "  Trips  ").await.unwrap();
        assert_eq!(made["name"], "Trips");
        assert_eq!(made["kind"], "Video");
        assert_eq!(made["itemsCount"], 0);
        assert_eq!(create("Video", "   ").await.unwrap_err(), NAME_REQUIRED);
        assert_eq!(create("Video", "Trips").await.unwrap_err(), NAME_TAKEN);
        assert_eq!(create("Movie", "Trips").await.unwrap_err(), KIND_INVALID);
        // The same name is free in the other kind.
        create("Audio", "Trips").await.unwrap();
        let videos = lib
            .call("collections-find-all", vec![json!({"kind": "Video"})])
            .await
            .unwrap();
        assert_eq!(videos.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn renaming_keeps_names_unique_and_unknown_ids_fail() {
        let lib = Library::open().await;
        let trips = lib.create("Video", "Trips").await;
        lib.create("Video", "Talks").await;
        let rename = |id: &str, name: &str| {
            lib.call("collections-update", vec![json!(id), json!({"name": name})])
        };
        assert_eq!(
            rename(&trips, "Journeys").await.unwrap()["name"],
            "Journeys"
        );
        assert_eq!(rename(&trips, "Talks").await.unwrap_err(), NAME_TAKEN);
        assert_eq!(rename(&trips, "").await.unwrap_err(), NAME_REQUIRED);
        assert_eq!(rename("nope", "X").await.unwrap_err(), NOT_FOUND);
        let all = lib
            .call("collections-find-all", vec![json!({"kind": "Video"})])
            .await
            .unwrap();
        let names: Vec<_> = all
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].clone())
            .collect();
        assert_eq!(names, vec![json!("Journeys"), json!("Talks")]);
    }

    #[tokio::test]
    async fn adding_is_idempotent_appends_in_order_and_checks_the_kind() {
        let lib = Library::open().await;
        for id in ["v1", "v2", "v3"] {
            lib.media("videos", id).await;
        }
        lib.media("audios", "a1").await;
        let trips = lib.create("Video", "Trips").await;
        let add = |ids: Value| lib.call("collections-add-items", vec![json!(trips), ids]);
        add(json!(["v2", "v1"])).await.unwrap();
        let again = add(json!(["v1", "v3", "v3"])).await.unwrap();
        assert_eq!(again["itemsCount"], 3);
        assert_eq!(lib.members(&trips).await, ["v2", "v1", "v3"]);
        // An audio id, or one that does not exist, cannot join a video collection, and
        // nothing from the same call is added.
        assert_eq!(add(json!(["a1"])).await.unwrap_err(), TARGET_MISSING);
        assert_eq!(add(json!(["gone"])).await.unwrap_err(), TARGET_MISSING);
        assert_eq!(lib.members(&trips).await, ["v2", "v1", "v3"]);
        assert_eq!(add(json!(["v1", "a1"])).await.unwrap_err(), TARGET_MISSING);
        assert_eq!(lib.members(&trips).await.len(), 3);
    }

    #[tokio::test]
    async fn removing_renumbers_and_moving_reorders_and_clamps() {
        let lib = Library::open().await;
        for id in ["v1", "v2", "v3", "v4"] {
            lib.media("videos", id).await;
        }
        let trips = lib.create("Video", "Trips").await;
        lib.call(
            "collections-add-items",
            vec![json!(trips), json!(["v1", "v2", "v3", "v4"])],
        )
        .await
        .unwrap();
        let removed = lib
            .call(
                "collections-remove-items",
                vec![json!(trips), json!(["v2"])],
            )
            .await
            .unwrap();
        assert_eq!(removed["itemsCount"], 3);
        assert_eq!(lib.members(&trips).await, ["v1", "v3", "v4"]);
        assert_eq!(lib.positions(&trips).await, [0, 1, 2]);

        let mv = |target: &str, to: i64| {
            lib.call(
                "collections-move-item",
                vec![json!(trips), json!(target), json!(to)],
            )
        };
        mv("v4", 0).await.unwrap();
        assert_eq!(lib.members(&trips).await, ["v4", "v1", "v3"]);
        mv("v4", 99).await.unwrap();
        assert_eq!(lib.members(&trips).await, ["v1", "v3", "v4"]);
        mv("v4", -5).await.unwrap();
        assert_eq!(lib.members(&trips).await, ["v4", "v1", "v3"]);
        assert_eq!(lib.positions(&trips).await, [0, 1, 2]);
        assert_eq!(mv("v2", 0).await.unwrap_err(), TARGET_MISSING);
    }

    #[tokio::test]
    async fn destroying_a_collection_removes_its_items_and_keeps_the_media() {
        let lib = Library::open().await;
        lib.media("videos", "v1").await;
        let trips = lib.create("Video", "Trips").await;
        lib.call("collections-add-items", vec![json!(trips), json!(["v1"])])
            .await
            .unwrap();
        assert!(
            lib.call("collections-destroy", vec![json!(trips)])
                .await
                .unwrap()
                .is_null()
        );
        assert_eq!(lib.members(&trips).await.len(), 0);
        assert_eq!(
            lib.call("collections-destroy", vec![json!(trips)])
                .await
                .unwrap_err(),
            NOT_FOUND
        );
        let conn = lib.backend.connected().await.unwrap().db.conn().unwrap();
        let videos = rows::query_scalar(&conn, "SELECT count(*) FROM `videos`", vec![])
            .await
            .unwrap();
        assert_eq!(videos, Some(json!(1)));
    }

    #[tokio::test]
    async fn for_target_lists_the_collections_of_that_kind_holding_it() {
        let lib = Library::open().await;
        lib.media("videos", "v1").await;
        let (trips, talks) = (
            lib.create("Video", "Trips").await,
            lib.create("Video", "Talks").await,
        );
        lib.create("Video", "Empty").await;
        for id in [&trips, &talks] {
            lib.call("collections-add-items", vec![json!(id), json!(["v1"])])
                .await
                .unwrap();
        }
        let found = lib
            .call(
                "collections-for-target",
                vec![json!({"kind": "Video", "targetId": "v1"})],
            )
            .await
            .unwrap();
        let mut found: Vec<_> = found
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_string())
            .collect();
        found.sort();
        let mut expected = vec![trips, talks];
        expected.sort();
        assert_eq!(found, expected);
        let audio = lib
            .call(
                "collections-for-target",
                vec![json!({"kind": "Audio", "targetId": "v1"})],
            )
            .await
            .unwrap();
        assert_eq!(audio, json!([]));
    }

    #[tokio::test]
    async fn a_collection_lists_only_its_members_in_position_order() {
        let lib = Library::open().await;
        for id in ["v1", "v2", "v3"] {
            lib.media("videos", id).await;
        }
        let trips = lib.create("Video", "Trips").await;
        lib.call(
            "collections-add-items",
            vec![json!(trips), json!(["v3", "v1"])],
        )
        .await
        .unwrap();
        let ids = |list: Value| -> Vec<String> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|video| video["id"].as_str().unwrap().to_string())
                .collect()
        };
        let list = |options: Value| async {
            ids(lib.call("videos-find-all", vec![options]).await.unwrap())
        };
        // `order` is ignored inside a collection: the backend owns the rank.
        let options = json!({"collectionId": trips, "order": [["name", "ASC"]]});
        assert_eq!(list(options).await, ["v3", "v1"]);
        lib.call(
            "collections-move-item",
            vec![json!(trips), json!("v1"), json!(0)],
        )
        .await
        .unwrap();
        assert_eq!(list(json!({"collectionId": trips})).await, ["v1", "v3"]);
        assert_eq!(
            list(json!({"collectionId": trips, "query": "v3"})).await,
            ["v3"]
        );
        assert_eq!(list(json!({})).await.len(), 3);
        // A video collection has no audios.
        let audios = lib
            .call("audios-find-all", vec![json!({"collectionId": trips})])
            .await
            .unwrap();
        assert_eq!(audios, json!([]));
    }

    #[tokio::test]
    async fn destroying_a_video_removes_it_from_its_collections() {
        let lib = Library::open().await;
        for id in ["v1", "v2", "v3"] {
            lib.media("videos", id).await;
        }
        let trips = lib.create("Video", "Trips").await;
        lib.call(
            "collections-add-items",
            vec![json!(trips), json!(["v1", "v2", "v3"])],
        )
        .await
        .unwrap();
        lib.call("videos-destroy", vec![json!("v2")]).await.unwrap();
        assert_eq!(lib.members(&trips).await, ["v1", "v3"]);
        assert_eq!(lib.positions(&trips).await, [0, 1]);
        let found = lib
            .call("collections-find-all", vec![json!({"kind": "Video"})])
            .await
            .unwrap();
        assert_eq!(found[0]["itemsCount"], 2);
    }
}
