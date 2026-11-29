//! `conversations` namespace (`src/main/db/handlers/conversations-handler.ts`,
//! `src/main/db/models/conversation.ts`).
//!
//! Handlers that catch an error send it to the renderer as an `on-notification`
//! event and answer `undefined` (null here), as the Electron handlers do.

mod migrate;
mod provider_selection;

use crate::backend::{Backend, Connected};
use crate::commands::messages::{MESSAGE, message_json};
use crate::db::query::Find;
use crate::db::rows::{self, Column, Kind, Model, Row};
use crate::i18n::t;
use crate::ipc::IpcResult;
use provider_selection::{clean, is_retired_enjoy_url, is_supported_provider, truthy};
use serde_json::{Map, Value, json};

pub const fn column(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

pub const CONVERSATION: Model = Model {
    table: "conversations",
    columns: &[
        column("id", "id", Kind::Text),
        column("name", "name", Kind::Text),
        column("engine", "engine", Kind::Text),
        column("configuration", "configuration", Kind::Json),
        column("createdAt", "created_at", Kind::Date),
        column("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    Some(match channel {
        "conversations-find-all" => swallow(backend, find_all(backend, arg(0)).await),
        "conversations-find-one" => swallow(backend, find_one(backend, arg(0)).await),
        "conversations-create" => swallow(backend, create(backend, arg(0)).await),
        "conversations-update" => update(backend, arg(0), arg(1)).await,
        "conversations-destroy" => destroy(backend, arg(0)).await,
        "conversations-migrate" => migrate(backend, arg(0)).await,
        _ => return None,
    })
}

/// `event.sender.send("on-notification", { type: "error", message })`.
pub fn notify_error(backend: &Backend, message: &str) {
    (backend.events)(
        "on-notification",
        vec![json!({ "type": "error", "message": message })],
    );
}

/// A handler's `.catch((err) => { send(...); })`: the error becomes a notification, the call succeeds with `undefined`.
pub fn swallow(backend: &Backend, result: Result<Value, String>) -> IpcResult {
    result.or_else(|message| {
        notify_error(backend, &message);
        Ok(Value::Null)
    })
}

/// `Conversation.toJSON()`: the virtual getters first, then the columns.
pub fn conversation_json(row: &Row) -> Value {
    let columns = CONVERSATION.to_json(row);
    let configuration = columns.get("configuration");
    let get = |key: &str| configuration.and_then(|config| config.get(key));
    let mut object = Map::new();
    object.insert(
        "type".into(),
        get("type")
            .filter(|kind| truthy(kind))
            .cloned()
            .unwrap_or_else(|| "gpt".into()),
    );
    for (attr, value) in [
        ("model", get("model")),
        ("roleDefinition", get("roleDefinition")),
        ("language", get("tts").and_then(|tts| tts.get("language"))),
    ] {
        if let Some(value) = value {
            object.insert(attr.into(), value.clone());
        }
    }
    object.extend(columns);
    Value::Object(object)
}

async fn find_by_id(connected: &Connected, id: &Value) -> Result<Option<Row>, String> {
    let conn = connected.db.conn()?;
    Find::default()
        .eq(&CONVERSATION, "id", id)?
        .first(&conn, &CONVERSATION)
        .await
}

async fn find_all(backend: &Backend, options: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    let find = Find::default().where_object(&CONVERSATION, options.get("where"))?;
    let find = match options.get("order") {
        None => {
            let mut find = find.order_by(&CONVERSATION, "createdAt", "DESC")?;
            // Rows created in the same millisecond come back newest first.
            find.order.push("rowid DESC".into());
            find
        }
        order => find.order_value(&CONVERSATION, order)?,
    };
    let rows = find
        .page(options.get("limit"), options.get("offset"))
        .all(&conn, &CONVERSATION)
        .await?;
    let mut conversations = Vec::with_capacity(rows.len());
    for row in &rows {
        let Value::Object(mut conversation) = conversation_json(row) else {
            continue;
        };
        // include: messages where role = "user", limit 1 per conversation (Sequelize's groupedLimit).
        let first_user_message = rows::query_rows(
            &conn,
            &format!(
                "SELECT {} FROM `messages` WHERE `conversation_id` = ?1 AND `role` = 'user' ORDER BY rowid LIMIT 1",
                MESSAGE.select_list()
            ),
            vec![rows::encode(&conversation["id"], Kind::Text)],
        )
        .await?;
        conversation.insert(
            "messages".into(),
            Value::Array(first_user_message.iter().map(message_json).collect()),
        );
        conversations.push(Value::Object(conversation));
    }
    Ok(Value::Array(conversations))
}

async fn find_one(backend: &Backend, where_: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    let row = Find::default()
        .where_object(&CONVERSATION, Some(where_))?
        .first(&conn, &CONVERSATION)
        .await?;
    Ok(row.as_ref().map_or(Value::Null, conversation_json))
}

fn not_null(model: &str, attr: &str) -> String {
    format!("notNull Violation: {model}.{attr} cannot be null")
}

/// The `@BeforeSave validateConfiguration` hook. It may rewrite the engine and the
/// configuration's model for a tts conversation, as the model does.
fn validate_configuration(engine: &mut Value, configuration: &mut Value) -> Result<(), String> {
    let get = |config: &Value, key: &str| config.get(key).cloned().unwrap_or(Value::Null);
    let kind = Some(get(configuration, "type"))
        .filter(truthy)
        .unwrap_or_else(|| "gpt".into());
    if kind == "tts" {
        let tts = get(configuration, "tts");
        if !truthy(&tts) {
            return Err(t("models.conversation.ttsConfigurationIsRequired", &[]));
        }
        if !truthy(&get(&tts, "engine")) {
            return Err(t("models.conversation.ttsEngineIsRequired", &[]));
        }
        if !truthy(&get(&tts, "model")) {
            return Err("models.conversation.ttsModelIsRequired".into());
        }
        if !provider_selection::synthesis_configured(&tts) {
            return Err("provider_selection_required".into());
        }
        *engine = get(&tts, "engine");
        if let Value::Object(config) = configuration {
            config.insert("model".into(), get(&tts, "model"));
        }
    }
    if kind == "gpt" {
        let model = get(configuration, "model");
        if !truthy(&model) {
            return Err(t("models.conversation.modelIsRequired", &[]));
        }
        if !provider_selection::text_provider_configured(engine, &model) {
            return Err("provider_selection_required".into());
        }
    }
    Ok(())
}

async fn create(backend: &Backend, params: &Value) -> Result<Value, String> {
    let connected = backend.connected().await?;
    let field = |key: &str| params.get(key).cloned().unwrap_or(Value::Null);
    let (name, mut engine, mut configuration) =
        (field("name"), field("engine"), field("configuration"));
    let violations: Vec<String> = [
        ("name", &name),
        ("engine", &engine),
        ("configuration", &configuration),
    ]
    .into_iter()
    .filter(|(_, value)| value.is_null())
    .map(|(attr, _)| not_null("Conversation", attr))
    .collect();
    if !violations.is_empty() {
        return Err(violations.join(",\n"));
    }
    validate_configuration(&mut engine, &mut configuration)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = rows::now_sqlite_date();
    let conn = connected.db.conn()?;
    rows::execute(
        &conn,
        "INSERT INTO `conversations` (`id`, `name`, `engine`, `configuration`, `created_at`, `updated_at`) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        vec![
            id.clone().into(),
            rows::encode(&name, Kind::Text),
            rows::encode(&engine, Kind::Text),
            rows::encode(&configuration, Kind::Json),
            now.into(),
        ],
    )
    .await?;
    let record = conversation_json(&created_row(&connected, &id).await?);
    backend.notify("Conversation", &json!(id), "create", record.clone());
    Ok(record)
}

async fn created_row(connected: &Connected, id: &str) -> Result<Row, String> {
    find_by_id(connected, &json!(id))
        .await?
        .ok_or_else(|| format!("Conversation {id} vanished after insert"))
}

async fn update(backend: &Backend, id: &Value, params: &Value) -> IpcResult {
    update_conversation(backend, id, params)
        .await
        .map_err(|error| {
            notify_error(
                backend,
                &if error == "provider_selection_required" {
                    t("providerSelectionRequired", &[])
                } else {
                    t("somethingWentWrong", &[])
                },
            );
            error
        })
}

async fn update_conversation(backend: &Backend, id: &Value, params: &Value) -> IpcResult {
    let connected = backend.connected().await?;
    let row = find_by_id(&connected, id)
        .await?
        .ok_or_else(|| t("models.conversation.notFound", &[]))?;
    let current = CONVERSATION.to_json(&row);
    let mut merged = match current.get("configuration") {
        Some(Value::Object(config)) => config.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Object(patch)) = params.get("configuration") {
        merged.extend(patch.clone());
    }
    let next_engine = params
        .get("engine")
        .filter(|engine| !engine.is_null())
        .or_else(|| current.get("engine"))
        .cloned()
        .unwrap_or(Value::Null);
    let is_gpt = merged.get("type") == Some(&json!("gpt"));
    let model = merged.get("model").cloned().unwrap_or(Value::Null);
    if is_gpt
        && (!next_engine.as_str().is_some_and(is_supported_provider)
            || clean(&model).is_empty()
            || is_retired_enjoy_url(merged.get("baseUrl").unwrap_or(&Value::Null)))
    {
        return Err("provider_selection_required".into());
    }
    let mut engine = if is_gpt {
        next_engine
    } else {
        current.get("engine").cloned().unwrap_or(Value::Null)
    };
    let mut configuration = Value::Object(merged);
    // `update({ name: undefined })` leaves the name alone; an explicit null fails validation.
    let name = match params.get("name") {
        Some(Value::Null) => return Err(not_null("Conversation", "name")),
        Some(name) => name.clone(),
        None => current.get("name").cloned().unwrap_or(Value::Null),
    };
    validate_configuration(&mut engine, &mut configuration)?;
    let conn = connected.db.conn()?;
    rows::execute(
        &conn,
        "UPDATE `conversations` SET `name` = ?1, `engine` = ?2, `configuration` = ?3, `updated_at` = ?4 WHERE `id` = ?5",
        vec![
            rows::encode(&name, Kind::Text),
            rows::encode(&engine, Kind::Text),
            rows::encode(&configuration, Kind::Json),
            rows::now_sqlite_date().into(),
            rows::encode(id, Kind::Text),
        ],
    )
    .await?;
    let id = id.as_str().unwrap_or_default();
    Ok(conversation_json(&created_row(&connected, id).await?))
}

async fn destroy(backend: &Backend, id: &Value) -> IpcResult {
    let connected = backend.connected().await?;
    let Some(row) = find_by_id(&connected, id).await? else {
        notify_error(backend, &t("models.conversation.notFound", &[]));
        return Err("Cannot read properties of null (reading 'destroy')".into());
    };
    let conn = connected.db.conn()?;
    let key = rows::encode(id, Kind::Text);
    rows::execute(
        &conn,
        "DELETE FROM `conversations` WHERE `id` = ?1",
        vec![key.clone()],
    )
    .await?;
    backend.notify("Conversation", id, "destroy", conversation_json(&row));
    // The BeforeDestroy hook destroys each message (their speeches are not ported, see messages).
    let messages = Find::default()
        .eq(&MESSAGE, "conversationId", id)?
        .all(&conn, &MESSAGE)
        .await?;
    for message in &messages {
        let record = message_json(message);
        rows::execute(
            &conn,
            "DELETE FROM `messages` WHERE `id` = ?1",
            vec![rows::encode(&record["id"], Kind::Text)],
        )
        .await?;
        let message_id = record["id"].clone();
        backend.notify("Message", &message_id, "destroy", record);
    }
    Ok(Value::Null)
}

async fn migrate(backend: &Backend, id: &Value) -> IpcResult {
    let connected = backend.connected().await?;
    let row = find_by_id(&connected, id)
        .await?
        .ok_or_else(|| t("models.conversation.notFound", &[]))?;
    migrate::to_chat(backend, &connected, &CONVERSATION.to_json(&row)).await?;
    Ok(Value::Null)
}
