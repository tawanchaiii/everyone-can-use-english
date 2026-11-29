//! `Conversation#migrateToChat`: copy a conversation into a ChatAgent, a Chat, a
//! ChatMember and one ChatMessage per message. The Chat and ChatAgent rows are written
//! with plain SQL here because their own namespaces are separate units; the hooks
//! these models fire on this path are reproduced (ChatAgent and Chat `create`).

use super::provider_selection::{
    REQUIRED, migrate_chat_config, migrate_gpt_config, migrate_tts_config, non_empty, truthy,
};
use crate::backend::{Backend, Connected};
use crate::commands::messages::{MESSAGE, message_json};
use crate::commands::user_settings;
use crate::db::rows::{self, Kind};
use crate::i18n::t;
use serde_json::{Map, Value, json};
use turso::Connection;

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// JavaScript's `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub async fn to_chat(
    backend: &Backend,
    connected: &Connected,
    conversation: &Map<String, Value>,
) -> Result<(), String> {
    let conversation_id = conversation["id"].as_str().unwrap_or_default();
    let source = format!("conversations://{conversation_id}");
    let conn = connected.db.conn()?;
    let existing = rows::query_scalar(
        &conn,
        "SELECT `id` FROM `chat_agents` WHERE `source` = ?1 LIMIT 1",
        vec![source.clone().into()],
    )
    .await?;
    if existing.is_some() {
        return Ok(());
    }

    let null = Value::Null;
    let configuration = &conversation["configuration"];
    let setting = |key: &str| configuration.get(key);
    let engine = conversation.get("engine").unwrap_or(&null);
    let is_tts = setting("type") == Some(&json!("tts"));

    let mut gpt_source = Map::new();
    gpt_source.insert("engine".into(), engine.clone());
    for (key, from) in [
        ("model", "model"),
        ("baseUrl", "baseUrl"),
        ("temperature", "temperature"),
        ("maxCompletionTokens", "maxTokens"),
        ("presencePenalty", "presencePenalty"),
        ("frequencyPenalty", "frequencyPenalty"),
        ("historyBufferSize", "historyBufferSize"),
        ("numberOfChoices", "numberOfChoices"),
    ] {
        if let Some(value) = setting(from) {
            gpt_source.insert(key.into(), value.clone());
        }
    }
    let mut defaults = (json!(REQUIRED), json!(""));
    if non_empty(gpt_source.get("engine")).is_none() || non_empty(gpt_source.get("model")).is_none()
    {
        let saved = user_settings::get(connected, "gpt_engine").await?;
        let pick = |value: Option<&Value>, fallback: &Value| {
            value
                .filter(|value| truthy(value))
                .unwrap_or(fallback)
                .clone()
        };
        defaults = (
            pick(saved.get("name"), &defaults.0),
            pick(saved.pointer("/models/default"), &defaults.1),
        );
    }
    let gpt = migrate_gpt_config(&gpt_source, (&defaults.0, &defaults.1));
    let tts = migrate_tts_config(setting("tts"));

    let name = conversation["name"].as_str().unwrap_or_default();
    let agent_name = tts
        .get("voice")
        .and_then(Value::as_str)
        .filter(|voice| !voice.is_empty())
        .filter(|_| is_tts)
        .unwrap_or(name);
    let prompt = setting("roleDefinition").cloned();
    let agent_config = if is_tts {
        json!({ "tts": tts })
    } else {
        let mut config = Map::new();
        if let Some(prompt) = &prompt {
            config.insert("prompt".into(), prompt.clone());
        }
        Value::Object(config)
    };
    let agent_id = uuid();
    let now = rows::now_sqlite_date();
    let avatar = format!(
        "https://api.dicebear.com/9.x/shapes/svg?seed={}",
        encode_uri_component(agent_name)
    );
    let agent_type = if is_tts { "TTS" } else { "GPT" };
    rows::execute(
        &conn,
        "INSERT INTO `chat_agents` (`id`, `name`, `config`, `created_at`, `updated_at`, `description`, `type`, `avatar_url`, `source`) VALUES (?1, ?2, ?3, ?4, ?4, '', ?5, ?6, ?7)",
        vec![
            agent_id.clone().into(),
            agent_name.into(),
            agent_config.to_string().into(),
            now.clone().into(),
            agent_type.into(),
            avatar.clone().into(),
            source.clone().into(),
        ],
    )
    .await?;
    let mut record = json!({
        "id": agent_id,
        "name": agent_name,
        "type": agent_type,
        "source": source,
        "description": "",
        "config": agent_config,
        "updatedAt": rows::sqlite_date_to_iso(&now),
        "createdAt": rows::sqlite_date_to_iso(&now),
        "avatarUrl": avatar,
    });
    // ChatAgent#prompt virtual: `config.prompt`, absent when undefined.
    if let (Some(prompt), false) = (agent_config.get("prompt"), is_tts) {
        record["prompt"] = prompt.clone();
    }
    backend.notify("ChatAgent", &json!(agent_id), "create", record);

    let selected_stt = user_settings::get(connected, "stt_engine").await?;
    let chat_id = uuid();
    let member_config = if is_tts {
        json!({ "tts": tts })
    } else {
        json!({ "gpt": gpt, "tts": tts })
    };
    let chat_config = migrate_chat_config(setting("sttEngine"), setting("stt"), &selected_stt);
    conn.execute("BEGIN", ())
        .await
        .map_err(|error| error.to_string())?;
    let copied = copy_rows(
        &conn,
        conversation_id,
        &CopyIds {
            chat: &chat_id,
            agent: &agent_id,
            is_tts,
        },
        &t("newChat", &[]),
        &chat_config,
        &member_config,
    )
    .await;
    match copied {
        Ok(()) => conn
            .execute("COMMIT", ())
            .await
            .map_err(|error| error.to_string())?,
        Err(error) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(error);
        }
    };
    // Chat.notify reads the chat back outside the transaction, before it commits: it finds
    // nothing and sends `{ id }` as the record.
    backend.notify("Chat", &json!(chat_id), "create", json!({ "id": chat_id }));
    Ok(())
}

struct CopyIds<'a> {
    chat: &'a str,
    agent: &'a str,
    is_tts: bool,
}

async fn copy_rows(
    conn: &Connection,
    conversation_id: &str,
    ids: &CopyIds<'_>,
    chat_name: &str,
    chat_config: &Value,
    member_config: &Value,
) -> Result<(), String> {
    let now = rows::now_sqlite_date();
    let chat_type = if ids.is_tts { "TTS" } else { "CONVERSATION" };
    rows::execute(
        conn,
        "INSERT INTO `chats` (`id`, `name`, `config`, `created_at`, `updated_at`, `type`) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        vec![
            ids.chat.into(),
            chat_name.into(),
            chat_config.to_string().into(),
            now.clone().into(),
            chat_type.into(),
        ],
    )
    .await?;
    let member_id = uuid();
    rows::execute(
        conn,
        "INSERT INTO `chat_members` (`id`, `chat_id`, `user_id`, `user_type`, `config`, `created_at`, `updated_at`) VALUES (?1, ?2, ?3, 'ChatAgent', ?4, ?5, ?5)",
        vec![
            member_id.clone().into(),
            ids.chat.into(),
            ids.agent.into(),
            member_config.to_string().into(),
            now.clone().into(),
        ],
    )
    .await?;
    let messages = rows::query_rows(
        conn,
        &format!(
            "SELECT {} FROM `messages` WHERE `conversation_id` = ?1 ORDER BY `created_at` ASC",
            MESSAGE.select_list()
        ),
        vec![conversation_id.into()],
    )
    .await?;
    for row in &messages {
        let message = message_json(row);
        let assistant = message["role"] == "assistant";
        let chat_message_id = uuid();
        let (member, agent) = if assistant {
            (turso::Value::Text(member_id.clone()), ids.agent.into())
        } else {
            (turso::Value::Null, turso::Value::Null)
        };
        // Sequelize stamps `updated_at` with the save time even when one is given.
        rows::execute(
            conn,
            "INSERT INTO `chat_messages` (`id`, `member_id`, `chat_id`, `content`, `state`, `created_at`, `updated_at`, `role`, `category`, `agent_id`, `mentions`) VALUES (?1, ?2, ?3, ?4, 'completed', ?5, ?6, ?7, 'DEFAULT', ?8, '[]')",
            vec![
                chat_message_id.clone().into(),
                member,
                ids.chat.into(),
                rows::encode(&message["content"], Kind::Text),
                rows::encode(&message["createdAt"], Kind::Date),
                now.clone().into(),
                if message["role"] == "user" { "USER" } else { "AGENT" }.into(),
                agent,
            ],
        )
        .await?;
        if ids.is_tts {
            rows::execute(
                conn,
                "UPDATE `speeches` SET `source_id` = ?1, `source_type` = 'ChatMessage', `updated_at` = ?2 WHERE `source_id` = ?3 AND `source_type` = 'Message'",
                vec![chat_message_id.into(), now.clone().into(), message["id"].as_str().unwrap_or_default().into()],
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(encode_uri_component("Talk two"), "Talk%20two");
        assert_eq!(encode_uri_component("a-b_c.d!~*'()"), "a-b_c.d!~*'()");
        assert_eq!(encode_uri_component("ก"), "%E0%B8%81");
    }
}
