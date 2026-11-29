//! `chatMembers` namespace (`src/main/db/handlers/chat-members-handler.ts`,
//! `src/main/db/models/chat-member.ts`).

use super::chat_agents::{self, AGENT};
use super::chat_common::{
    Event, Obj, changes, delete_by, emit_all, event, find_by_id, flush_late, insert, is_null,
    not_null, now_iso, object_arg, str_arg, str_of, update,
};
use super::{chat_messages, chats};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{Column, Kind, Model, Row, query_scalar};
use crate::i18n::t;
use crate::ipc::IpcResult;
use serde_json::Value;
use turso::Connection;

const fn column(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

pub const MEMBER: Model = Model {
    table: "chat_members",
    columns: &[
        column("id", "id", Kind::Text),
        column("chatId", "chat_id", Kind::Text),
        column("userId", "user_id", Kind::Text),
        column("userType", "user_type", Kind::Text),
        column("config", "config", Kind::Json),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let op = channel.strip_prefix("chat-members-")?;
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
        "find-all" => {
            let mut members = Vec::new();
            for row in find(&object_arg(args.first()))?.all(&conn, &MEMBER).await? {
                members.push(Value::Object(member_with_agent(&conn, &row).await?));
            }
            Ok(Value::Array(members))
        }
        "find-one" => {
            let row = find(&object_arg(args.first()))?
                .first(&conn, &MEMBER)
                .await?;
            match row {
                Some(row) => Ok(Value::Object(member_with_agent(&conn, &row).await?)),
                None => Ok(Value::Null),
            }
        }
        "create" => create(backend, &conn, &object_arg(args.first())).await,
        "update" => {
            update_member(
                backend,
                &conn,
                str_arg(args.first()),
                &object_arg(args.get(1)),
            )
            .await
        }
        _ => destroy(backend, &conn, str_arg(args.first())).await,
    }
}

/// The options go straight to `findAll`. Without an `order` SQLite walks the unique
/// `(chat_id, user_id)` index, so rows of a chat come back by agent id.
fn find(options: &Obj) -> Result<Find, String> {
    let mut find = Find::default()
        .where_object(&MEMBER, options.get("where"))?
        .order_value(&MEMBER, options.get("order"))?;
    if find.order.is_empty() {
        find = find
            .order_by(&MEMBER, "chatId", "ASC")?
            .order_by(&MEMBER, "userId", "ASC")?;
    }
    Ok(find.page(options.get("limit"), options.get("offset")))
}

/// `toJSON()` of a member with its default-scope `agent`: the `name` getter first, then the columns.
pub fn member_json(row: &Row, agent: Option<Obj>) -> Obj {
    let mut out = Obj::new();
    if let Some(name) = agent.as_ref().and_then(|agent| agent.get("name")) {
        out.insert("name".into(), name.clone());
    }
    out.extend(MEMBER.to_json(row));
    out.insert("agent".into(), agent.map_or(Value::Null, Value::Object));
    out
}

pub async fn member_with_agent(conn: &Connection, row: &Row) -> Result<Obj, String> {
    let user_id = str_of(&MEMBER.to_json(row), "userId");
    let agent = chat_agents::load_agent(conn, &user_id).await?;
    Ok(member_json(row, agent))
}

pub async fn load_member(conn: &Connection, id: &str) -> Result<Option<Obj>, String> {
    match find_by_id(conn, &MEMBER, id).await? {
        Some(row) => Ok(Some(member_with_agent(conn, &row).await?)),
        None => Ok(None),
    }
}

pub async fn members_of_chat(conn: &Connection, chat_id: &str) -> Result<Vec<Obj>, String> {
    let rows = Find::default()
        .eq(&MEMBER, "chatId", &Value::String(chat_id.into()))?
        .order_by(&MEMBER, "userId", "ASC")?
        .all(conn, &MEMBER)
        .await?;
    let mut members = Vec::new();
    for row in &rows {
        members.push(member_with_agent(conn, row).await?);
    }
    Ok(members)
}

async fn create(backend: &Backend, conn: &Connection, data: &Obj) -> IpcResult {
    let chat_id = match data.get("chatId") {
        None => return Err(r#"WHERE parameter "id" has invalid "undefined" value"#.into()),
        Some(id) => id.clone(),
    };
    let chat = Find::default()
        .where_object(&chats::CHAT, Some(&serde_json::json!({ "id": chat_id })))?
        .first(conn, &chats::CHAT)
        .await?
        .ok_or_else(|| t("models.chats.notFound", &[]))?;
    if matches!(
        chats::CHAT
            .to_json(&chat)
            .get("type")
            .and_then(Value::as_str),
        Some("TTS" | "STT")
    ) {
        return Err(t("models.chatMembers.cannotAddMemberToThisChat", &[]));
    }
    let agent = match data.get("userId") {
        None => return Err(r#"WHERE parameter "id" has invalid "undefined" value"#.into()),
        Some(user_id) => Find::default()
            .where_object(&AGENT, Some(&serde_json::json!({ "id": user_id })))?
            .first(conn, &AGENT)
            .await?
            .ok_or_else(|| t("models.chatAgents.notFound", &[]))?,
    };
    if AGENT.to_json(&agent).get("type").and_then(Value::as_str) != Some("GPT") {
        return Err(t(
            "models.chatMembers.onlyGPTAgentCanBeAddedToThisChat",
            &[],
        ));
    }

    let mut events = Vec::new();
    let id = insert_member(conn, data).await?;
    after_create(conn, &id, &mut events).await?;
    let member = load_member(conn, &id).await?.unwrap_or_default();
    emit_all(backend, events);
    Ok(Value::Object(member))
}

/// `ChatMember.create`: validate, take the column defaults, and insert. Returns the new id.
pub async fn insert_member(conn: &Connection, data: &Obj) -> Result<String, String> {
    not_null(
        "ChatMember",
        &[
            ("chatId", is_null(data.get("chatId"))),
            ("userId", is_null(data.get("userId"))),
            ("userType", is_null(data.get("userType"))),
        ],
    )?;
    let id = match data.get("id") {
        Some(Value::String(id)) if !id.is_empty() => id.clone(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let mut values: Vec<(String, Value)> = vec![("id".into(), Value::String(id.clone()))];
    for column in MEMBER.columns {
        if matches!(column.attr, "id" | "createdAt" | "updatedAt") {
            continue;
        }
        if let Some(value) = data.get(column.attr) {
            values.push((column.attr.into(), value.clone()));
        }
    }
    let taken = query_scalar(
        conn,
        "SELECT count(*) FROM `chat_members` WHERE `chat_id` = ?1 AND `user_id` = ?2",
        vec![
            crate::db::rows::encode(&data["chatId"], Kind::Text),
            crate::db::rows::encode(&data["userId"], Kind::Text),
        ],
    )
    .await?;
    if taken != Some(Value::from(0)) {
        return Err("Validation error".into());
    }
    let stamp = now_iso();
    values.push(("createdAt".into(), stamp.clone()));
    values.push(("updatedAt".into(), stamp));
    insert(conn, &MEMBER, &values).await?;
    Ok(id)
}

/// The AfterCreate hooks of an added member, as they come out when the chat is already
/// committed: the chat is touched (and its type settled again), the agent is touched, the
/// member is announced, and the chat gets its "has joined" message.
async fn after_create(conn: &Connection, id: &str, events: &mut Vec<Event>) -> Result<(), String> {
    let member = load_member(conn, id).await?.unwrap_or_default();
    let chat_id = str_of(&member, "chatId");
    let user_id = str_of(&member, "userId");
    let agent = chat_agents::bump(conn, &user_id).await?;
    if let Some(agent) = &agent {
        events.push(event("ChatAgent", "update", agent.clone()));
    }
    let member = load_member(conn, id).await?.unwrap_or_default();
    events.push(event("ChatMember", "create", member));
    chats::touch_with_hooks(conn, &chat_id, events).await?;
    if let Some(agent) = &agent {
        chat_messages::announce(conn, &chat_id, agent, "joined", events).await?;
    }
    Ok(())
}

async fn update_member(backend: &Backend, conn: &Connection, id: &str, data: &Obj) -> IpcResult {
    let row = find_by_id(conn, &MEMBER, id)
        .await?
        .ok_or_else(|| t("models.chatMember.notFound", &[]))?;
    let current = MEMBER.to_json(&row);
    let changed = changes(&MEMBER, &current, data);
    let null_in = |attr: &str| {
        changed
            .iter()
            .any(|(name, value)| name == attr && value.is_null())
    };
    not_null(
        "ChatMember",
        &[
            ("chatId", null_in("chatId")),
            ("userId", null_in("userId")),
            ("userType", null_in("userType")),
        ],
    )?;
    if !changed.is_empty() {
        update(conn, &MEMBER, id, &changed, true).await?;
        if let Some(member) = load_member(conn, id).await? {
            emit_all(backend, vec![event("ChatMember", "update", member)]);
        }
    }
    Ok(Value::Object(
        load_member(conn, id).await?.unwrap_or_default(),
    ))
}

async fn destroy(backend: &Backend, conn: &Connection, id: &str) -> IpcResult {
    // `chatMember.chatId` on a member that does not exist.
    let row = find_by_id(conn, &MEMBER, id)
        .await?
        .ok_or("Cannot read properties of null (reading 'chatId')")?;
    let chat_id = str_of(&MEMBER.to_json(&row), "chatId");
    let agents = members_of_chat(conn, &chat_id)
        .await?
        .iter()
        .filter(|member| member.get("userType").and_then(Value::as_str) == Some("ChatAgent"))
        .count();
    if agents <= 1 {
        return Err(t("models.chatMember.atLeastOneAgent", &[]));
    }
    let mut events = Vec::new();
    let member = destroy_member(conn, &row, &mut events).await?;
    if let Some(Value::Object(agent)) = member.get("agent") {
        chat_messages::announce(conn, &chat_id, agent, "left", &mut events).await?;
    }
    emit_all(backend, events);
    Ok(Value::Object(member))
}

/// `chatMember.destroy()` and its AfterDestroy hooks: the member's own messages go
/// without events (`hooks: false`), then the destroy event. The caller posts the
/// "has left the chat" message, which the hook sends later and not always.
pub async fn destroy_member(
    conn: &Connection,
    row: &Row,
    events: &mut Vec<Event>,
) -> Result<Obj, String> {
    let member = member_with_agent(conn, row).await?;
    let id = str_of(&member, "id");
    delete_by(conn, MEMBER.table, "id", &id).await?;
    delete_by(conn, chat_messages::MESSAGE.table, "member_id", &id).await?;
    events.push(event("ChatMember", "destroy", member.clone()));
    Ok(member)
}
