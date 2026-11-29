//! `chatAgents` namespace (`src/main/db/handlers/chat-agents-handler.ts`,
//! `src/main/db/models/chat-agent.ts`).

use super::chat_common::{
    Event, Obj, build_find, changes, delete_by, emit_all, encode_uri_component, event, find_by_id,
    flush_late, insert, is_null, not_null, now_iso, object_arg, str_arg, str_of, truthy, update,
};
use super::{chat_members, chats};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{Column, Kind, Model, Row, execute};
use crate::i18n::t;
use crate::ipc::IpcResult;
use serde_json::Value;
use std::collections::HashSet;
use turso::Connection;

const fn column(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

pub const AGENT: Model = Model {
    table: "chat_agents",
    columns: &[
        column("id", "id", Kind::Text),
        column("type", "type", Kind::Text),
        column("name", "name", Kind::Text),
        column("description", "description", Kind::Text),
        column("avatarUrl", "avatar_url", Kind::Text),
        column("source", "source", Kind::Text),
        column("config", "config", Kind::Json),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let op = channel.strip_prefix("chat-agents-")?;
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
    let id = str_arg(args.first());
    match op {
        "find-all" => find_all(&conn, args).await,
        "find-one" => {
            let options = object_arg(args.first());
            let find = Find::default()
                .where_object(&AGENT, options.get("where"))?
                .order_value(&AGENT, options.get("order"))?;
            match find.first(&conn, &AGENT).await? {
                Some(row) => Ok(Value::Object(agent_json(&row))),
                None => Ok(Value::Null),
            }
        }
        "create" => create(backend, &conn, &object_arg(args.first())).await,
        "update" => update_agent(backend, &conn, id, &object_arg(args.get(1))).await,
        _ => destroy(backend, &conn, id).await,
    }
}

/// `toJSON()`: the `prompt` getter comes first, then the columns.
pub fn agent_json(row: &Row) -> Obj {
    let json = AGENT.to_json(row);
    let mut out = Obj::new();
    if let Some(prompt) = json
        .get("config")
        .and_then(Value::as_object)
        .and_then(|config| config.get("prompt"))
    {
        out.insert("prompt".into(), prompt.clone());
    }
    out.extend(json);
    out
}

pub async fn load_agent(conn: &Connection, id: &str) -> Result<Option<Obj>, String> {
    Ok(find_by_id(conn, &AGENT, id)
        .await?
        .map(|row| agent_json(&row)))
}

/// `chatAgent.update({ updatedAt: new Date() })`: the agent as it is after the bump.
pub async fn bump(conn: &Connection, id: &str) -> Result<Option<Obj>, String> {
    if find_by_id(conn, &AGENT, id).await?.is_none() {
        return Ok(None);
    }
    update(conn, &AGENT, id, &[], true).await?;
    load_agent(conn, id).await
}

async fn find_all(conn: &Connection, args: &[Value]) -> IpcResult {
    let options = object_arg(args.first());
    let find = build_find(
        &AGENT,
        &options,
        Some("name"),
        &[],
        &[("updatedAt", "DESC")],
    )?;
    let agents = find.all(conn, &AGENT).await?;
    Ok(Value::Array(
        agents
            .iter()
            .map(|row| Value::Object(agent_json(row)))
            .collect(),
    ))
}

fn default_avatar(name: &Value) -> Value {
    let name = name
        .as_str()
        .map_or_else(|| name.to_string(), str::to_string);
    Value::String(format!(
        "https://api.dicebear.com/9.x/shapes/svg?seed={}",
        encode_uri_component(&name)
    ))
}

async fn create(backend: &Backend, conn: &Connection, data: &Obj) -> IpcResult {
    not_null("ChatAgent", &[("name", is_null(data.get("name")))])?;
    let id = match data.get("id") {
        Some(id) if truthy(Some(id)) => id.clone(),
        _ => Value::String(uuid::Uuid::new_v4().to_string()),
    };
    let mut values: Vec<(String, Value)> = vec![("id".into(), id.clone())];
    for column in AGENT.columns {
        if matches!(column.attr, "id" | "createdAt" | "updatedAt") {
            continue;
        }
        if let Some(value) = data.get(column.attr) {
            values.push((column.attr.into(), value.clone()));
        }
    }
    // `setupDefaultAvatar`, a BeforeSave hook.
    if !truthy(data.get("avatarUrl")) {
        values.retain(|(attr, _)| attr != "avatarUrl");
        values.push((
            "avatarUrl".into(),
            default_avatar(data.get("name").unwrap_or(&Value::Null)),
        ));
    }
    let stamp = now_iso();
    values.push(("createdAt".into(), stamp.clone()));
    values.push(("updatedAt".into(), stamp));
    insert(conn, &AGENT, &values).await?;

    // The created instance only holds what was set, not the columns left at their default.
    let present: HashSet<&str> = values.iter().map(|(attr, _)| attr.as_str()).collect();
    let row = find_by_id(conn, &AGENT, id.as_str().unwrap_or_default())
        .await?
        .ok_or("Chat agent was not saved")?;
    let record: Obj = agent_json(&row)
        .into_iter()
        .filter(|(key, _)| key == "prompt" || present.contains(key.as_str()))
        .collect();
    emit_all(backend, vec![event("ChatAgent", "create", record.clone())]);
    Ok(Value::Object(record))
}

async fn update_agent(backend: &Backend, conn: &Connection, id: &str, data: &Obj) -> IpcResult {
    let row = find_by_id(conn, &AGENT, id)
        .await?
        .ok_or_else(|| t("models.chatAgent.notFound", &[]))?;
    let current = AGENT.to_json(&row);
    let mut changed = changes(&AGENT, &current, data);
    let stamp = !changed.is_empty();
    not_null(
        "ChatAgent",
        &[(
            "name",
            changed
                .iter()
                .any(|(attr, value)| attr == "name" && value.is_null()),
        )],
    )?;
    let after = |attr: &str| {
        changed
            .iter()
            .find(|(name, _)| name == attr)
            .map(|(_, value)| value)
            .or_else(|| current.get(attr))
    };
    if !truthy(after("avatarUrl")) {
        let avatar = default_avatar(after("name").unwrap_or(&Value::Null));
        changed.retain(|(attr, _)| attr != "avatarUrl");
        changed.push(("avatarUrl".into(), avatar));
    }
    if changed.is_empty() {
        return Ok(Value::Object(agent_json(&row)));
    }
    update(conn, &AGENT, id, &changed, stamp).await?;
    let record = load_agent(conn, id).await?.unwrap_or_default();
    emit_all(backend, vec![event("ChatAgent", "update", record.clone())]);
    Ok(Value::Object(record))
}

async fn destroy(backend: &Backend, conn: &Connection, id: &str) -> IpcResult {
    let row = find_by_id(conn, &AGENT, id)
        .await?
        .ok_or_else(|| t("models.chatAgent.notFound", &[]))?;
    let mut events = Vec::new();
    execute(conn, "BEGIN", vec![]).await?;
    match destroy_in_transaction(conn, id, &agent_json(&row), &mut events).await {
        Ok(()) => execute(conn, "COMMIT", vec![]).await?,
        Err(error) => {
            execute(conn, "ROLLBACK", vec![]).await?;
            return Err(error);
        }
    };
    emit_all(backend, events);
    Ok(Value::Null)
}

/// The handler destroys every chat the agent is the only member of, then the agent, whose
/// own cascade destroys the memberships left. The "has left the chat" messages that a member's
/// destroy hook posts are not posted: Electron looks the agent up while its delete is still
/// pending in the transaction, and the recordings show no such message.
async fn destroy_in_transaction(
    conn: &Connection,
    id: &str,
    agent: &Obj,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let agent_id = Value::String(id.into());
    let memberships = Find::default()
        .eq(&chat_members::MEMBER, "userId", &agent_id)?
        .all(conn, &chat_members::MEMBER)
        .await?;
    let chat_ids: Vec<Value> = memberships
        .iter()
        .map(|row| chat_members::MEMBER.to_json(row)["chatId"].clone())
        .collect();
    if !chat_ids.is_empty() {
        let chats = Find::default()
            .where_object(&chats::CHAT, Some(&serde_json::json!({ "id": chat_ids })))?
            .all(conn, &chats::CHAT)
            .await?;
        for chat in chats {
            let chat_id = str_of(&chats::CHAT.to_json(&chat), "id");
            let members = chat_members::members_of_chat(conn, &chat_id).await?;
            if members
                .iter()
                .all(|member| member.get("userId") == Some(&agent_id))
            {
                chats::destroy_chat(conn, &chat_id, false, events).await?;
            }
        }
    }
    let remaining = Find::default()
        .eq(&chat_members::MEMBER, "userId", &agent_id)?
        .all(conn, &chat_members::MEMBER)
        .await?;
    for member in remaining {
        chat_members::destroy_member(conn, &member, events).await?;
    }
    delete_by(conn, AGENT.table, "id", id).await?;
    events.push(event("ChatAgent", "destroy", agent.clone()));
    delete_by(conn, chat_members::MEMBER.table, "user_id", id).await
}
