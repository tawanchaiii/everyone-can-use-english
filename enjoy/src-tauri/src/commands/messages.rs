//! `messages` namespace (`src/main/db/handlers/messages-handler.ts`,
//! `src/main/db/models/message.ts`).
//!
//! Not ported: the `speeches` include and the speech side of the model. Reads answer
//! `speeches: []`, `messages-create-speech` answers `not_ported` once the message
//! exists, and destroying a message leaves its speech rows and files alone. They come
//! with the `speeches` namespace.

use crate::backend::{Backend, Connected};
use crate::commands::conversations::{CONVERSATION, column, conversation_json, swallow};
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model, Row};
use crate::i18n::t;
use crate::ipc::IpcResult;
use serde_json::{Map, Value, json};

pub const MESSAGE: Model = Model {
    table: "messages",
    columns: &[
        column("id", "id", Kind::Text),
        column("conversationId", "conversation_id", Kind::Text),
        column("role", "role", Kind::Text),
        column("content", "content", Kind::Text),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    Some(match channel {
        "messages-find-all" => swallow(backend, find_all(backend, arg(0)).await),
        "messages-find-one" => swallow(backend, find_one(backend, arg(0)).await),
        "messages-create" => swallow(backend, create(backend, arg(0)).await),
        "messages-create-in-batch" => swallow(backend, create_in_batch(backend, arg(0)).await),
        "messages-update" => swallow(backend, update(backend, arg(0), arg(1)).await),
        "messages-destroy" => swallow(backend, destroy(backend, arg(0)).await),
        "messages-create-speech" => create_speech(backend, arg(0)).await,
        _ => return None,
    })
}

/// `Message.toJSON()` without includes.
pub fn message_json(row: &Row) -> Value {
    Value::Object(MESSAGE.to_json(row))
}

async fn find_by_id(connected: &Connected, id: &Value) -> Result<Option<Row>, String> {
    let conn = connected.db.conn()?;
    Find::default()
        .eq(&MESSAGE, "id", id)?
        .first(&conn, &MESSAGE)
        .await
}

fn with_speeches(mut message: Value) -> Value {
    message["speeches"] = json!([]);
    message
}

async fn find_all(backend: &Backend, options: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    let find = Find::default().where_object(&MESSAGE, options.get("where"))?;
    let find = match options.get("order") {
        None => {
            let mut find = find.order_by(&MESSAGE, "createdAt", "DESC")?;
            // Rows created in the same millisecond come back newest first.
            find.order.push("rowid DESC".into());
            find
        }
        order => find.order_value(&MESSAGE, order)?,
    };
    let rows = find
        .page(options.get("limit"), options.get("offset"))
        .all(&conn, &MESSAGE)
        .await?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| with_speeches(message_json(row)))
            .collect(),
    ))
}

async fn find_one(backend: &Backend, where_: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    let Some(row) = Find::default()
        .where_object(&MESSAGE, Some(where_))?
        .first(&conn, &MESSAGE)
        .await?
    else {
        return Ok(Value::Null);
    };
    let mut message = message_json(&row);
    let conversation = Find::default()
        .eq(&CONVERSATION, "id", &message["conversationId"])?
        .first(&conn, &CONVERSATION)
        .await?;
    message["conversation"] = conversation.as_ref().map_or(Value::Null, conversation_json);
    Ok(with_speeches(message))
}

/// What `Message.create` does for the attributes the handlers pass: validation, defaults, INSERT.
/// Returns the stored row as `toJSON` shows it. `id` and `createdAt` are used when given.
async fn insert(conn: &turso::Connection, params: &Value) -> Result<Row, String> {
    let field = |key: &str| params.get(key).cloned().unwrap_or(Value::Null);
    let (conversation_id, role, content) =
        (field("conversationId"), field("role"), field("content"));
    let violations: Vec<String> = [("role", &role), ("content", &content)]
        .into_iter()
        .filter(|(_, value)| value.is_null())
        .map(|(attr, _)| format!("notNull Violation: Message.{attr} cannot be null"))
        .collect();
    if !violations.is_empty() {
        return Err(violations.join(",\n"));
    }
    if conversation_id.is_null() {
        return Err(
            "SQLITE_CONSTRAINT: NOT NULL constraint failed: messages.conversation_id".into(),
        );
    }
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
    let now = rows::now_sqlite_date();
    let created_at = match params.get("createdAt") {
        Some(date) => rows::encode(date, Kind::Date),
        None => now.clone().into(),
    };
    rows::execute(
        conn,
        "INSERT INTO `messages` (`id`, `conversation_id`, `role`, `content`, `created_at`, `updated_at`) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            id.clone().into(),
            rows::encode(&conversation_id, Kind::Text),
            rows::encode(&role, Kind::Text),
            rows::encode(&content, Kind::Text),
            created_at,
            now.into(),
        ],
    )
    .await?;
    Find::default()
        .eq(&MESSAGE, "id", &json!(id))?
        .first(conn, &MESSAGE)
        .await?
        .ok_or_else(|| format!("Message {id} vanished after insert"))
}

/// The `@AfterCreate` hook.
fn notify_created(backend: &Backend, row: &Row) -> Value {
    let record = message_json(row);
    backend.notify("Message", &record["id"], "create", record.clone());
    record
}

async fn create(backend: &Backend, params: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    // The handler passes only these three attributes to `Message.create`.
    let picked: Map<String, Value> = ["conversationId", "role", "content"]
        .into_iter()
        .filter_map(|key| Some((key.to_string(), params.get(key)?.clone())))
        .collect();
    let row = insert(&conn, &Value::Object(picked)).await?;
    Ok(notify_created(backend, &row))
}

async fn create_in_batch(backend: &Backend, messages: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    let Value::Array(messages) = messages else {
        return Err("messages is not iterable".into());
    };
    conn.execute("BEGIN", ())
        .await
        .map_err(|error| error.to_string())?;
    for message in messages {
        match insert(&conn, message).await {
            Ok(row) => {
                notify_created(backend, &row);
            }
            Err(error) => {
                // Electron never closes this transaction; rolling back is the closest defined outcome.
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(error);
            }
        }
    }
    conn.execute("COMMIT", ())
        .await
        .map_err(|error| error.to_string())?;
    Ok(Value::Null)
}

fn not_found() -> String {
    t("models.message.notFound", &[])
}

async fn update(backend: &Backend, id: &Value, params: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let row = find_by_id(&connected, id).await?.ok_or_else(not_found)?;
    // `message.update({ content })` is not awaited and, with `undefined` or an unchanged
    // content, does nothing. A `null` content fails validation unseen.
    if let Some(content) = params.get("content").filter(|content| !content.is_null())
        && content != &message_json(&row)["content"]
    {
        let conn = connected.db.conn()?;
        rows::execute(
            &conn,
            "UPDATE `messages` SET `content` = ?1, `updated_at` = ?2 WHERE `id` = ?3",
            vec![
                rows::encode(content, Kind::Text),
                rows::now_sqlite_date().into(),
                rows::encode(id, Kind::Text),
            ],
        )
        .await?;
    }
    Ok(Value::Null)
}

async fn destroy(backend: &Backend, id: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let row = find_by_id(&connected, id).await?.ok_or_else(not_found)?;
    let conn = connected.db.conn()?;
    rows::execute(
        &conn,
        "DELETE FROM `messages` WHERE `id` = ?1",
        vec![rows::encode(id, Kind::Text)],
    )
    .await?;
    backend.notify("Message", id, "destroy", message_json(&row));
    Ok(Value::Null)
}

async fn create_speech(backend: &Backend, id: &Value) -> IpcResult {
    let connected = backend.connected().await?;
    find_by_id(&connected, id).await?.ok_or_else(not_found)?;
    Err(crate::ipc::not_ported("messages-create-speech"))
}
