//! `chatMessages` namespace (`src/main/db/handlers/chat-messages-handler.ts`,
//! `src/main/db/models/chat-message.ts`).
//!
//! Recordings and speech files are out of scope: a message that has either answers
//! `not_ported`, and `recordingUrl` is only handled up to the missing-file error.

use super::chat_common::{
    Event, Obj, build_find, changes, delete_by, emit_all, event, find_by_id, flush_late, insert,
    is_null, not_null, now_iso, object_arg, str_arg, str_of, touch, truthy, update,
};
use super::{chat_agents, chat_members, chats};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{Column, Kind, Model, Row, query_scalar};
use crate::ipc::{IpcResult, not_ported};
use serde_json::Value;
use std::path::PathBuf;
use turso::Connection;

const fn column(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

pub const MESSAGE: Model = Model {
    table: "chat_messages",
    columns: &[
        column("id", "id", Kind::Text),
        column("chatId", "chat_id", Kind::Text),
        column("role", "role", Kind::Text),
        column("category", "category", Kind::Text),
        column("memberId", "member_id", Kind::Text),
        column("agentId", "agent_id", Kind::Text),
        column("mentions", "mentions", Kind::Json),
        column("content", "content", Kind::Text),
        column("state", "state", Kind::Text),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let op = channel.strip_prefix("chat-messages-")?;
    if !matches!(
        op,
        "find-all" | "find-one" | "create" | "update" | "destroy"
    ) {
        return None;
    }
    flush_late(backend);
    Some(run(backend, op, args).await)
}

async fn run(backend: &Backend, op: &str, args: &[Value]) -> IpcResult {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    match op {
        "find-all" => find_all(&conn, &object_arg(args.first())).await,
        // The handler takes the `where` itself, not the options.
        "find-one" => {
            let find = Find::default()
                .where_object(&MESSAGE, args.first())?
                .order_by(&MESSAGE, "createdAt", "ASC")?;
            match find.first(&conn, &MESSAGE).await? {
                Some(row) => Ok(Value::Object(message_json(&conn, &row).await?)),
                None => Ok(Value::Null),
            }
        }
        "create" => create_message(backend, &conn, object_arg(args.first())).await,
        "update" => {
            update_message(
                backend,
                &conn,
                str_arg(args.first()),
                object_arg(args.get(1)),
            )
            .await
        }
        _ => destroy(backend, &conn, str_arg(args.first())).await,
    }
}

/// The default scope orders by `createdAt`, and a caller's `order` is appended after it.
async fn find_all(conn: &Connection, options: &Obj) -> IpcResult {
    let find = build_find(
        &MESSAGE,
        options,
        Some("content"),
        &[("createdAt", "ASC")],
        &[],
    )?;
    let mut messages = Vec::new();
    for row in find.all(conn, &MESSAGE).await? {
        messages.push(Value::Object(message_json(conn, &row).await?));
    }
    Ok(Value::Array(messages))
}

/// `toJSON()` with the default scope's includes: `member` (with its agent), `agent`,
/// `recording` and `speech`.
pub async fn message_json(conn: &Connection, row: &Row) -> Result<Obj, String> {
    let mut out = MESSAGE.to_json(row);
    let id = str_of(&out, "id");
    let member = match out.get("memberId").and_then(Value::as_str) {
        Some(member_id) => chat_members::load_member(conn, member_id).await?,
        None => None,
    };
    let agent = match out.get("agentId").and_then(Value::as_str) {
        Some(agent_id) => chat_agents::load_agent(conn, agent_id).await?,
        None => None,
    };
    let media = query_scalar(
        conn,
        "SELECT (SELECT count(*) FROM `recordings` WHERE `target_id` = ?1 AND `target_type` = 'ChatMessage') + (SELECT count(*) FROM `speeches` WHERE `source_id` = ?1 AND `source_type` = 'ChatMessage')",
        vec![id.into()],
    )
    .await?;
    if media != Some(Value::from(0)) {
        return Err(not_ported("chat-messages:recording-or-speech"));
    }
    out.insert("member".into(), member.map_or(Value::Null, Value::Object));
    out.insert("agent".into(), agent.map_or(Value::Null, Value::Object));
    out.insert("recording".into(), Value::Null);
    out.insert("speech".into(), Value::Null);
    Ok(out)
}

pub async fn load_message(conn: &Connection, id: &str) -> Result<Option<Obj>, String> {
    match find_by_id(conn, &MESSAGE, id).await? {
        Some(row) => Ok(Some(message_json(conn, &row).await?)),
        None => Ok(None),
    }
}

/// `enjoyUrlToPath` for the files a renderer can hand over: library URLs resolve below
/// the library folder, anything else is a path already.
fn url_to_path(backend: &Backend, url: &str) -> Result<PathBuf, String> {
    const MEDIA: [&str; 5] = ["audios", "videos", "recordings", "speeches", "segments"];
    let Some(rest) = url.strip_prefix("enjoy://library/") else {
        return Ok(PathBuf::from(url));
    };
    if MEDIA.iter().any(|kind| rest.starts_with(kind)) {
        let user_data = backend
            .user_data_path()?
            .ok_or("User data path is not ready")?;
        Ok(user_data.join(rest))
    } else {
        Ok(backend.library_path()?.join(rest))
    }
}

/// `fs.readFileSync(path)` before `Recording.createFromBlob`, which is not ported.
fn read_recording(backend: &Backend, url: &str, channel: &str) -> Result<(), String> {
    let path = url_to_path(backend, url)?;
    match std::fs::metadata(&path) {
        Ok(_) => Err(not_ported(&format!("{channel}:recordingUrl"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "ENOENT: no such file or directory, open '{}'",
            path.display()
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// `ChatMessage.create` with its hooks, `reload()` included: the saved message.
pub async fn create(conn: &Connection, data: &Obj, events: &mut Vec<Event>) -> Result<Obj, String> {
    not_null(
        "ChatMessage",
        &[
            ("chatId", is_null(data.get("chatId"))),
            ("state", matches!(data.get("state"), Some(Value::Null))),
        ],
    )?;
    let id = match data.get("id") {
        Some(Value::String(id)) if !id.is_empty() => id.clone(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let mut values: Obj = Obj::new();
    values.insert("id".into(), Value::String(id.clone()));
    for column in MESSAGE.columns {
        if matches!(column.attr, "id" | "createdAt" | "updatedAt") {
            continue;
        }
        if let Some(value) = data.get(column.attr) {
            values.insert(column.attr.into(), value.clone());
        }
    }
    for (attr, default) in [
        ("category", Value::from("DEFAULT")),
        ("mentions", Value::Array(Vec::new())),
        ("state", Value::from("pending")),
    ] {
        values.entry(attr).or_insert(default);
    }
    // BeforeSave: `setupRole` and `setupAgentId`.
    let member_id = values
        .get("memberId")
        .filter(|id| truthy(Some(id)))
        .cloned();
    if !truthy(values.get("role")) {
        let role = if member_id.is_some() { "AGENT" } else { "USER" };
        values.insert("role".into(), Value::from(role));
    }
    if let (false, Some(member_id)) = (truthy(values.get("agentId")), &member_id) {
        let member =
            chat_members::load_member(conn, member_id.as_str().unwrap_or_default()).await?;
        if let Some(member) = member {
            values.insert("agentId".into(), member["userId"].clone());
        }
    }
    let stamp = now_iso();
    values.insert("createdAt".into(), stamp.clone());
    values.insert("updatedAt".into(), stamp);
    insert(conn, &MESSAGE, &values.into_iter().collect::<Vec<_>>()).await?;

    // AfterCreate: `updateChat` touches the chat and the author's agent without their hooks.
    let chat_id = str_of(data, "chatId");
    if find_by_id(conn, &chats::CHAT, &chat_id).await?.is_some() {
        touch(conn, &chats::CHAT, &chat_id).await?;
    }
    if let Some(member_id) = member_id.as_ref().and_then(Value::as_str) {
        if let Some(Value::Object(agent)) = chat_members::load_member(conn, member_id)
            .await?
            .and_then(|member| member.get("agent").cloned())
        {
            touch(conn, &chat_agents::AGENT, &str_of(&agent, "id")).await?;
        }
    }
    let message = load_message(conn, &id)
        .await?
        .ok_or("Chat message was not saved")?;
    events.push(event("ChatMessage", "create", message.clone()));
    Ok(message)
}

/// The system message a member's join or leave posts: `<agent name> has <what> the chat.`
pub async fn announce(
    conn: &Connection,
    chat_id: &str,
    agent: &Obj,
    what: &str,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let name = agent.get("name").and_then(Value::as_str).unwrap_or("null");
    let category = if what == "joined" {
        "MEMBER_JOINED"
    } else {
        "MEMBER_LEFT"
    };
    let mut message = Obj::new();
    message.insert("chatId".into(), Value::from(chat_id));
    message.insert(
        "content".into(),
        Value::from(format!("{name} has {what} the chat.")),
    );
    message.insert("agentId".into(), agent["id"].clone());
    message.insert("role".into(), Value::from("SYSTEM"));
    message.insert("category".into(), Value::from(category));
    create(conn, &message, events).await.map(|_| ())
}

async fn create_message(backend: &Backend, conn: &Connection, mut data: Obj) -> IpcResult {
    let recording_url = data.remove("recordingUrl");
    if let Some(Value::String(url)) = recording_url.as_ref().filter(|url| truthy(Some(url))) {
        // The message is saved before the file is read, and stays when the read fails.
        let mut events = Vec::new();
        let missing = read_recording(backend, url, "chat-messages-create");
        if matches!(&missing, Err(error) if error.starts_with("not_ported")) {
            return missing.map(|()| Value::Null);
        }
        create(conn, &data, &mut events).await?;
        emit_all(backend, events);
        return missing.map(|()| Value::Null);
    }
    let mut events = Vec::new();
    let message = create(conn, &data, &mut events).await?;
    emit_all(backend, events);
    Ok(Value::Object(message))
}

async fn update_message(
    backend: &Backend,
    conn: &Connection,
    id: &str,
    mut data: Obj,
) -> IpcResult {
    let recording_url = data.remove("recordingUrl");
    let Some(row) = find_by_id(conn, &MESSAGE, id).await? else {
        return Ok(Value::Null);
    };
    // Fails with `not_ported` when the message has a recording or speech.
    let current = message_json(conn, &row).await?;
    if let Some(Value::String(url)) = recording_url.as_ref().filter(|url| truthy(Some(url))) {
        read_recording(backend, url, "chat-messages-update")?;
    }
    let mut changed = changes(&MESSAGE, &current, &data);
    let stamp = !changed.is_empty();
    let null_in = |attr: &str| {
        changed
            .iter()
            .any(|(name, value)| name == attr && value.is_null())
    };
    not_null(
        "ChatMessage",
        &[("chatId", null_in("chatId")), ("state", null_in("state"))],
    )?;
    // BeforeSave hooks run on updates too.
    let after = |changed: &[(String, Value)], attr: &str| {
        changed
            .iter()
            .find(|(name, _)| name == attr)
            .map(|(_, value)| value.clone())
            .or_else(|| current.get(attr).cloned())
    };
    let member_id = after(&changed, "memberId").filter(|id| truthy(Some(id)));
    if !truthy(after(&changed, "role").as_ref()) {
        let role = if member_id.is_some() { "AGENT" } else { "USER" };
        changed.retain(|(attr, _)| attr != "role");
        changed.push(("role".into(), Value::from(role)));
    }
    if let (false, Some(member_id)) = (truthy(after(&changed, "agentId").as_ref()), &member_id) {
        if let Some(member) =
            chat_members::load_member(conn, member_id.as_str().unwrap_or_default()).await?
        {
            changed.retain(|(attr, _)| attr != "agentId");
            changed.push(("agentId".into(), member["userId"].clone()));
        }
    }
    changed.retain(|(attr, value)| current.get(attr) != Some(value));
    if !changed.is_empty() {
        update(conn, &MESSAGE, id, &changed, stamp).await?;
        if let Some(message) = load_message(conn, id).await? {
            emit_all(backend, vec![event("ChatMessage", "update", message)]);
        }
    }
    Ok(Value::Object(
        load_message(conn, id).await?.unwrap_or(current),
    ))
}

async fn destroy(backend: &Backend, conn: &Connection, id: &str) -> IpcResult {
    let Some(message) = load_message(conn, id).await? else {
        return Ok(Value::Null);
    };
    let mut events = Vec::new();
    remove(conn, &message, &mut events).await?;
    emit_all(backend, events);
    Ok(Value::Object(message))
}

/// `message.destroy()`: the destroy event, then the AfterDestroy hook that deletes the
/// message's recording and speech rows (the files stay, as `Recording.destroy` is a bulk delete).
pub async fn remove(
    conn: &Connection,
    message: &Obj,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let id = str_of(message, "id");
    delete_by(conn, MESSAGE.table, "id", &id).await?;
    events.push(event("ChatMessage", "destroy", message.clone()));
    delete_by(conn, "recordings", "target_id", &id).await?;
    delete_by(conn, "speeches", "source_id", &id).await
}
