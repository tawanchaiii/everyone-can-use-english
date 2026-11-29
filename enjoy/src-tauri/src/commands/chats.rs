//! `chats` namespace (`src/main/db/handlers/chats-handler.ts`, `src/main/db/models/chat.ts`).

use super::chat_common::{
    Event, Obj, build_find, changes, defer, delete_by, emit_all, event, find_by_id, flush_late,
    insert, is_null, not_null, now_iso, object_arg, str_arg, str_of, truthy, update,
};
use super::{chat_agents, chat_members, chat_messages};
use crate::backend::{Backend, Connected};
use crate::commands::user_settings;
use crate::db::query::Find;
use crate::db::rows::{Column, Kind, Model, Row, execute};
use crate::i18n::t;
use crate::ipc::IpcResult;
use serde_json::{Value, json};
use turso::Connection;

const fn column(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

pub const CHAT: Model = Model {
    table: "chats",
    columns: &[
        column("id", "id", Kind::Text),
        column("type", "type", Kind::Text),
        column("name", "name", Kind::Text),
        column("digest", "digest", Kind::Text),
        column("config", "config", Kind::Json),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let op = channel.strip_prefix("chats-")?;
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
        "find-all" => find_all(&conn, object_arg(args.first())).await,
        "find-one" => find_one(&conn, object_arg(args.first())).await,
        "create" => create(backend, &connected, &conn, &object_arg(args.first())).await,
        "update" => {
            update_chat(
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

// ---- `toJSON()` ---------------------------------------------------------------------------

const LEARNING_ASR_ENGINES: [&str; 6] = [
    "cloudflare_workers_ai",
    "mai_transcribe",
    "openai",
    "azure_mai",
    "azure_speech",
    "local_server",
];
const SELECTION_REQUIRED: &str = "needs-selection";

fn non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

/// `migrateConversationChatConfig(config, "")`: the resolved `sttEngine`, plus the
/// `providerSelectionMigration` backup when the engine still has to be chosen.
fn migrate_config(config: &Value) -> Obj {
    let source = config.as_object();
    let field = |name: &str| source.and_then(|source| source.get(name));
    let engine = non_empty(field("sttEngine"))
        .or_else(|| non_empty(field("stt")))
        .unwrap_or_default();
    let clean = engine.trim();
    let mut out = Obj::new();
    if clean == "local" || LEARNING_ASR_ENGINES.contains(&clean) {
        out.insert("sttEngine".into(), Value::from(clean));
        return out;
    }
    let existing = field("providerSelectionMigration").filter(|backup| {
        backup.get("version") == Some(&json!(1))
            && backup.get("backup").is_some_and(Value::is_object)
    });
    let backup = existing.cloned().unwrap_or_else(|| {
        let mut backup = Obj::new();
        backup.insert("sttEngine".into(), Value::from(engine));
        if truthy(field("stt")) {
            backup.insert("stt".into(), field("stt").cloned().unwrap_or_default());
        }
        json!({ "version": 1, "backup": backup })
    });
    out.insert("sttEngine".into(), Value::from(SELECTION_REQUIRED));
    out.insert("providerSelectionMigration".into(), backup);
    out
}

/// `normalizeChatConfigForRead`.
fn normalize_config(config: &Value) -> Value {
    let Value::Object(source) = config else {
        return config.clone();
    };
    let mut out = source.clone();
    out.extend(migrate_config(config));
    Value::Object(out)
}

/// `toJSON()` with the default scope's `members` (each with its agent): the `membersCount`
/// and `sttEngine` getters first, then the columns, the config as it reads.
pub fn chat_json(row: &Row, members: Option<Vec<Obj>>) -> Obj {
    let mut json = CHAT.to_json(row);
    let mut out = Obj::new();
    if let Some(members) = &members {
        out.insert("membersCount".into(), Value::from(members.len()));
    }
    let config = json.get("config").cloned().unwrap_or_default();
    out.insert(
        "sttEngine".into(),
        migrate_config(&config)["sttEngine"].clone(),
    );
    json.insert("config".into(), normalize_config(&config));
    out.extend(json);
    if let Some(members) = members {
        out.insert(
            "members".into(),
            Value::Array(members.into_iter().map(Value::Object).collect()),
        );
    }
    out
}

pub async fn load_chat(conn: &Connection, id: &str) -> Result<Option<Obj>, String> {
    match find_by_id(conn, &CHAT, id).await? {
        Some(row) => {
            let members = chat_members::members_of_chat(conn, id).await?;
            Ok(Some(chat_json(&row, Some(members))))
        }
        None => Ok(None),
    }
}

async fn with_members(conn: &Connection, rows: &[Row]) -> IpcResult {
    let mut chats = Vec::new();
    for row in rows {
        let id = str_of(&CHAT.to_json(row), "id");
        let members = chat_members::members_of_chat(conn, &id).await?;
        chats.push(Value::Object(chat_json(row, Some(members))));
    }
    Ok(Value::Array(chats))
}

// ---- find ---------------------------------------------------------------------------------

async fn find_all(conn: &Connection, mut options: Obj) -> IpcResult {
    let agent_id = options.remove("chatAgentId").filter(|id| truthy(Some(id)));
    if let Some(agent_id) = agent_id {
        let memberships = Find::default()
            .eq(&chat_members::MEMBER, "userId", &agent_id)?
            .eq(&chat_members::MEMBER, "userType", &json!("ChatAgent"))?
            .all(conn, &chat_members::MEMBER)
            .await?;
        let chat_ids: Vec<Value> = memberships
            .iter()
            .map(|row| chat_members::MEMBER.to_json(row)["chatId"].clone())
            .collect();
        if chat_ids.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        // `where.id = { [Op.in]: chatIds }` replaces any `id` the caller asked for.
        let mut filter = object_arg(options.get("where"));
        filter.insert("id".into(), Value::Array(chat_ids));
        options.insert("where".into(), Value::Object(filter));
    }
    let find = build_find(&CHAT, &options, Some("name"), &[], &[("updatedAt", "DESC")])?;
    with_members(conn, &find.all(conn, &CHAT).await?).await
}

async fn find_one(conn: &Connection, options: Obj) -> IpcResult {
    let mut find = build_find(&CHAT, &options, None, &[], &[("updatedAt", "DESC")])?;
    if let Some(not @ Value::Object(_)) = options.get("not") {
        let negated = Find::default().where_object(&CHAT, Some(not))?;
        if !negated.clauses.is_empty() {
            find.clauses
                .push(format!("NOT ({})", negated.clauses.join(" AND ")));
            find.params.extend(negated.params);
        }
    }
    match find.first(conn, &CHAT).await? {
        Some(row) => Ok(with_members(conn, &[row]).await?[0].clone()),
        None => Ok(Value::Null),
    }
}

// ---- type ---------------------------------------------------------------------------------

/// `Chat.setupChatType`, the BeforeSave hook: the chat's type follows its members.
async fn setup_chat_type(conn: &Connection, chat_id: &str) -> Result<&'static str, String> {
    let members = chat_members::members_of_chat(conn, chat_id).await?;
    let agent_type = |member: &Obj| {
        member
            .get("agent")
            .and_then(|agent| agent.get("type"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match members.as_slice() {
        [] => Err(t("models.chat.atLeastOneAgent", &[])),
        [member] => match agent_type(member).as_deref() {
            None if member.get("agent").is_none_or(Value::is_null) => {
                Err(t("models.chat.atLeastOneAgent", &[]))
            }
            Some("GPT") => Ok("CONVERSATION"),
            Some("TTS") => Ok("TTS"),
            _ => Err(t("models.chat.invalidAgentType", &[])),
        },
        members => {
            if members
                .iter()
                .any(|member| agent_type(member).as_deref() != Some("GPT"))
            {
                Err(t("models.chat.onlyGPTAgentCanBeAddedToThisChat", &[]))
            } else {
                Ok("GROUP")
            }
        }
    }
}

/// `chat.update({ updatedAt: new Date() })` with hooks, as a new member triggers it. A hook
/// that throws only rejects an unawaited promise in Electron, so the chat is left alone.
pub async fn touch_with_hooks(
    conn: &Connection,
    chat_id: &str,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let Some(row) = find_by_id(conn, &CHAT, chat_id).await? else {
        return Ok(());
    };
    let Ok(kind) = setup_chat_type(conn, chat_id).await else {
        return Ok(());
    };
    let mut changed = Vec::new();
    if CHAT.to_json(&row).get("type") != Some(&json!(kind)) {
        changed.push(("type".to_string(), json!(kind)));
    }
    update(conn, &CHAT, chat_id, &changed, true).await?;
    if let Some(chat) = load_chat(conn, chat_id).await? {
        events.push(event("Chat", "update", chat));
    }
    Ok(())
}

// ---- create -------------------------------------------------------------------------------

async fn create(
    backend: &Backend,
    connected: &Connected,
    conn: &Connection,
    data: &Obj,
) -> IpcResult {
    let mut data = data.clone();
    let members = match data.remove("members") {
        Some(Value::Array(members)) if !members.is_empty() => members,
        _ => return Err(t("models.chat.atLeastOneAgent", &[])),
    };
    let user_ids: Vec<Value> = members
        .iter()
        .map(|member| member.get("userId").cloned().unwrap_or_default())
        .collect();
    let agents = Find::default()
        .where_object(&chat_agents::AGENT, Some(&json!({ "id": user_ids })))?
        .all(conn, &chat_agents::AGENT)
        .await?;
    let invalid = || t("models.chat.invalidMembers", &[]);
    if agents.len() != members.len() {
        return Err(invalid());
    }
    let types: Vec<String> = agents
        .iter()
        .map(|row| str_of(&chat_agents::AGENT.to_json(row), "type"))
        .collect();
    let kind = match types.as_slice() {
        [only] if only == "TTS" => "TTS",
        [only] if only == "GPT" => "CONVERSATION",
        [_, _, ..] if types.iter().all(|kind| kind == "GPT") => "GROUP",
        _ => return Err(invalid()),
    };

    if !truthy(
        data.get("config")
            .and_then(|config| config.get("sttEngine")),
    ) {
        match data.get_mut("config") {
            Some(Value::Object(config)) => {
                let engine = user_settings::get(connected, "stt_engine").await?;
                config.insert("sttEngine".into(), engine);
            }
            Some(Value::Null) => {
                return Err("Cannot set properties of null (setting 'sttEngine')".into());
            }
            None => {
                return Err("Cannot set properties of undefined (setting 'sttEngine')".into());
            }
            Some(_) => {}
        }
    }
    not_null("Chat", &[("name", is_null(data.get("name")))])?;
    // `{ type, ...chatData }`: a `type` in the data wins.
    if !data.contains_key("type") {
        data.insert("type".into(), Value::from(kind));
    }
    if !truthy(data.get("type")) {
        // `setupChatType` finds no members yet for a chat that came without a type.
        return Err(t("models.chat.atLeastOneAgent", &[]));
    }

    execute(conn, "BEGIN", vec![]).await?;
    let id = match insert_in_transaction(conn, &data, &members).await {
        Ok(id) => {
            execute(conn, "COMMIT", vec![]).await?;
            id
        }
        Err(error) => {
            execute(conn, "ROLLBACK", vec![]).await?;
            return Err(error);
        }
    };
    let chat = load_chat(conn, &id).await?.ok_or("Chat was not saved")?;
    let mut events = vec![event("Chat", "create", json_id(&id))];
    after_members_created(conn, &id, &members, &mut events, backend).await?;
    emit_all(backend, events);
    Ok(Value::Object(chat))
}

fn json_id(id: &str) -> Obj {
    let mut record = Obj::new();
    record.insert("id".into(), Value::from(id));
    record
}

async fn insert_in_transaction(
    conn: &Connection,
    data: &Obj,
    members: &[Value],
) -> Result<String, String> {
    let id = match data.get("id") {
        Some(Value::String(id)) if !id.is_empty() => id.clone(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let mut values: Vec<(String, Value)> = vec![("id".into(), Value::from(id.clone()))];
    for column in CHAT.columns {
        if matches!(column.attr, "id" | "createdAt" | "updatedAt") {
            continue;
        }
        if let Some(value) = data.get(column.attr) {
            values.push((column.attr.into(), value.clone()));
        }
    }
    let stamp = now_iso();
    values.push(("createdAt".into(), stamp.clone()));
    values.push(("updatedAt".into(), stamp));
    insert(conn, &CHAT, &values).await?;
    for member in members {
        // `{ chatId: chat.id, ...member }`
        let mut row = Obj::new();
        row.insert("chatId".into(), Value::from(id.clone()));
        row.extend(object_arg(Some(member)));
        chat_members::insert_member(conn, &row).await?;
    }
    Ok(id)
}

/// The members' AfterCreate hooks once the chat is committed. Each member touches its agent
/// and posts a "has joined" message. The `ChatMember` create event and the agent's update
/// event come only for the member created last: the others look their row up while the
/// transaction is still open and find nothing, or, for the agent, get their event late.
async fn after_members_created(
    conn: &Connection,
    chat_id: &str,
    members: &[Value],
    events: &mut Vec<Event>,
    backend: &Backend,
) -> Result<(), String> {
    let rows = Find::default()
        .eq(&chat_members::MEMBER, "chatId", &Value::from(chat_id))?
        .order_by(&chat_members::MEMBER, "createdAt", "ASC")?
        .all(conn, &chat_members::MEMBER)
        .await?;
    debug_assert_eq!(rows.len(), members.len());
    let last = rows.len().saturating_sub(1);
    for (index, row) in rows.iter().enumerate() {
        let member = chat_members::MEMBER.to_json(row);
        let agent = chat_agents::bump(conn, &str_of(&member, "userId")).await?;
        if let Some(agent) = &agent {
            let update = event("ChatAgent", "update", agent.clone());
            if index == last {
                events.push(update);
            } else {
                defer(backend, update);
            }
        }
        if index == last {
            if let Ok(member) = chat_members::member_with_agent(conn, row).await {
                events.push(event("ChatMember", "create", member));
            }
        }
        if let Some(agent) = &agent {
            chat_messages::announce(conn, chat_id, agent, "joined", events).await?;
        }
    }
    Ok(())
}

// ---- update -------------------------------------------------------------------------------

async fn update_chat(backend: &Backend, conn: &Connection, id: &str, data: &Obj) -> IpcResult {
    let row = find_by_id(conn, &CHAT, id)
        .await?
        .ok_or_else(|| t("models.chats.notFound", &[]))?;
    let current = CHAT.to_json(&row);
    let mut wanted = Obj::new();
    for attr in ["name", "config"] {
        if let Some(value) = data.get(attr) {
            wanted.insert(attr.into(), value.clone());
        }
    }
    let mut changed = changes(&CHAT, &current, &wanted);
    let stamp = !changed.is_empty();
    not_null(
        "Chat",
        &[(
            "name",
            changed
                .iter()
                .any(|(attr, value)| attr == "name" && value.is_null()),
        )],
    )?;
    let kind = setup_chat_type(conn, id).await?;
    if current.get("type") != Some(&json!(kind)) {
        changed.push(("type".into(), json!(kind)));
    }
    if !changed.is_empty() {
        update(conn, &CHAT, id, &changed, stamp).await?;
    }
    let chat = load_chat(conn, id).await?.unwrap_or_default();
    if !changed.is_empty() {
        emit_all(backend, vec![event("Chat", "update", chat.clone())]);
    }
    Ok(Value::Object(chat))
}

// ---- destroy ------------------------------------------------------------------------------

async fn destroy(backend: &Backend, conn: &Connection, id: &str) -> IpcResult {
    let chat = load_chat(conn, id)
        .await?
        .ok_or_else(|| t("models.chats.notFound", &[]))?;
    let mut events = Vec::new();
    destroy_chat(conn, id, true, &mut events).await?;
    emit_all(backend, events);
    Ok(Value::Object(chat))
}

/// `chat.destroy()`: Sequelize loads and destroys the chat's messages, then its members,
/// each with its own hooks, before it deletes the chat row (`onDelete: CASCADE, hooks: true`).
/// A destroyed member's hook then posts a "has left the chat" message, after the chat is gone,
/// so those messages stay behind without a chat when `announce_leave` is set.
pub async fn destroy_chat(
    conn: &Connection,
    id: &str,
    announce_leave: bool,
    events: &mut Vec<Event>,
) -> Result<(), String> {
    let messages = Find::default()
        .eq(&chat_messages::MESSAGE, "chatId", &Value::from(id))?
        .order_by(&chat_messages::MESSAGE, "createdAt", "ASC")?
        .all(conn, &chat_messages::MESSAGE)
        .await?;
    for row in &messages {
        let message = chat_messages::message_json(conn, row).await?;
        chat_messages::remove(conn, &message, events).await?;
    }
    let members = Find::default()
        .eq(&chat_members::MEMBER, "chatId", &Value::from(id))?
        .order_by(&chat_members::MEMBER, "userId", "ASC")?
        .all(conn, &chat_members::MEMBER)
        .await?;
    let mut left = Vec::new();
    for row in &members {
        let member = chat_members::destroy_member(conn, row, events).await?;
        if let Some(Value::Object(agent)) = member.get("agent") {
            left.push(agent.clone());
        }
    }
    delete_by(conn, CHAT.table, "id", id).await?;
    events.push(event("Chat", "destroy", json_id(id)));
    delete_by(conn, chat_members::MEMBER.table, "chat_id", id).await?;
    if announce_leave {
        for agent in &left {
            chat_messages::announce(conn, id, agent, "left", events).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_with_the_resolved_stt_engine() {
        assert_eq!(
            normalize_config(&json!({"sttEngine": "local", "extra": true})),
            json!({"sttEngine": "local", "extra": true})
        );
        assert_eq!(
            normalize_config(&json!({"stt": "openai"})),
            json!({"stt": "openai", "sttEngine": "openai"})
        );
        assert_eq!(
            normalize_config(&json!({"sttEngine": null})),
            json!({"sttEngine": "needs-selection", "providerSelectionMigration": {"version": 1, "backup": {"sttEngine": ""}}})
        );
        assert_eq!(
            normalize_config(&json!({"sttEngine": "enjoy_azure", "stt": "x"})),
            json!({"sttEngine": "needs-selection", "stt": "x", "providerSelectionMigration": {"version": 1, "backup": {"sttEngine": "enjoy_azure", "stt": "x"}}})
        );
        assert_eq!(normalize_config(&Value::Null), Value::Null);
    }
}
