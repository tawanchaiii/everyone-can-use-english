//! The provider-selection rules the Conversation model applies on save and when it
//! migrates to a Chat: `src/lib/provider-selection-migration.ts`,
//! `src/lib/conversation-migration.ts`, `src/lib/ai-providers.ts` (`isSupportedProvider`),
//! `src/lib/speech-models.ts` (`resolveTtsModel`) and `src/lib/network-policy.ts`
//! (`isRetiredEnjoyUrl`).

use serde_json::{Map, Value, json};

pub const REQUIRED: &str = "needs-selection";
const SUPPORTED: [&str; 12] = [
    "openai",
    "azure-openai",
    "gemini",
    "vertex-express",
    "deepseek",
    "openrouter",
    "ollama",
    "lmstudio",
    "codex-acp",
    "claude-acp",
    "opencode-acp",
    "antigravity-acp",
];
const OPENAI_TTS_MODELS: [&str; 3] = ["tts-1", "tts-1-hd", "gpt-4o-mini-tts"];
const LEARNING_ASR_ENGINES: [&str; 6] = [
    "cloudflare_workers_ai",
    "mai_transcribe",
    "openai",
    "azure_mai",
    "azure_speech",
    "local_server",
];
const RETIRED_ENJOY_ROOT: &str = "enjoy.bot";
const RETIRED_ENJOY_ALIASES: [&str; 2] = ["api.getenjoyapp.com", "enjoy-storage.baizhiheizi.com"];

pub fn is_supported_provider(name: &str) -> bool {
    SUPPORTED.contains(&name)
}

fn is_acp(name: &str) -> bool {
    matches!(
        name,
        "codex-acp" | "claude-acp" | "opencode-acp" | "antigravity-acp"
    )
}

/// The trimmed string, or `""` for anything else (`clean`).
pub fn clean(value: &Value) -> String {
    value
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// JavaScript truthiness of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// `resolveTextProviderSelection({ name, models: { default: model } }).status === "configured"`.
pub fn text_provider_configured(engine: &Value, model: &Value) -> bool {
    let name = clean(engine);
    is_supported_provider(&name) && (is_acp(&name) || !clean(model).is_empty())
}

/// `resolveTtsModel(engine, model)` succeeds.
fn tts_model_resolves(engine: &Value, model: &Value) -> bool {
    let raw = clean(model);
    if raw.is_empty() {
        return false;
    }
    match clean(engine).to_lowercase().as_str() {
        "openai" => {
            let lower = raw.to_lowercase();
            let normalized = lower.strip_prefix("openai/").map_or(&*lower, str::trim);
            OPENAI_TTS_MODELS.contains(&normalized)
        }
        "local_server" => true,
        "azure" => matches!(raw.to_lowercase().as_str(), "azure/speech" | "azure"),
        _ => false,
    }
}

/// `resolveSynthesisProviderSelection(value).status === "configured"`.
pub fn synthesis_configured(value: &Value) -> bool {
    let Some(record) = value.as_object() else {
        return false;
    };
    let null = Value::Null;
    let field = |name: &str| record.get(name).unwrap_or(&null);
    matches!(
        clean(field("engine")).as_str(),
        "openai" | "azure" | "local_server"
    ) && tts_model_resolves(field("engine"), field("model"))
        && !clean(field("voice")).is_empty()
}

/// `resolveTranscriptionProviderSelection(value)`: the engine when configured.
fn transcription_engine(value: &str) -> Option<String> {
    let engine = value.trim();
    (engine == "local" || LEARNING_ASR_ENGINES.contains(&engine)).then(|| engine.to_string())
}

pub fn is_retired_enjoy_url(value: &Value) -> bool {
    let Some(url) = value.as_str().and_then(|text| url::Url::parse(text).ok()) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default().trim().to_lowercase();
    let host = host.trim_end_matches('.');
    host == RETIRED_ENJOY_ROOT
        || host.ends_with(&format!(".{RETIRED_ENJOY_ROOT}"))
        || RETIRED_ENJOY_ALIASES.contains(&host)
}

/// `nonEmptyPersistedString`: the string itself unless blank or not a string.
pub fn non_empty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

fn binding_backup(value: Option<&Value>) -> Option<Value> {
    let record = value?.as_object()?;
    (record.get("version") == Some(&json!(1)) && record.get("backup")?.is_object())
        .then(|| Value::Object(record.clone()))
}

fn persisted(value: Option<&Value>, fallback: Option<&Value>) -> String {
    non_empty(value)
        .or_else(|| non_empty(fallback))
        .unwrap_or_default()
        .to_string()
}

/// `migrateConversationGptConfig(source, defaults)`. `source` keeps only the keys the
/// conversation had, as a JS object with `undefined` values serializes.
pub fn migrate_gpt_config(source: &Map<String, Value>, defaults: (&Value, &Value)) -> Value {
    let engine = persisted(source.get("engine"), Some(defaults.0));
    let model = persisted(source.get("model"), Some(defaults.1));
    let mut result = Map::new();
    result.insert("engine".into(), engine.clone().into());
    result.insert("model".into(), model.clone().into());
    if let Some(base_url) = non_empty(source.get("baseUrl")) {
        result.insert("baseUrl".into(), base_url.into());
    }
    for key in [
        "temperature",
        "maxCompletionTokens",
        "frequencyPenalty",
        "presencePenalty",
        "historyBufferSize",
        "numberOfChoices",
    ] {
        if let Some(value) = source.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    if is_supported_provider(&engine) && (is_acp(&engine) || !model.is_empty()) {
        return Value::Object(result);
    }
    result.insert("engine".into(), REQUIRED.into());
    result.insert("model".into(), "".into());
    let backup = binding_backup(source.get("providerSelectionMigration")).unwrap_or_else(|| {
        let mut backup = source.clone();
        backup.insert("engine".into(), engine.into());
        backup.insert("model".into(), model.into());
        json!({ "version": 1, "backup": backup })
    });
    result.insert("providerSelectionMigration".into(), backup);
    Value::Object(result)
}

/// `migrateConversationChatConfig({ sttEngine, stt }, defaultSttEngine)`.
pub fn migrate_chat_config(
    stt_engine: Option<&Value>,
    stt: Option<&Value>,
    default_stt_engine: &Value,
) -> Value {
    let fallback = non_empty(stt).map(|text| Value::String(text.into()));
    let engine = persisted(
        stt_engine,
        Some(fallback.as_ref().unwrap_or(default_stt_engine)),
    );
    if let Some(engine) = transcription_engine(&engine) {
        return json!({ "sttEngine": engine });
    }
    let mut backup = Map::new();
    backup.insert("sttEngine".into(), engine.into());
    if let Some(stt) = stt.filter(|value| truthy(value)) {
        backup.insert("stt".into(), stt.clone());
    }
    json!({
        "sttEngine": REQUIRED,
        "providerSelectionMigration": { "version": 1, "backup": backup },
    })
}

/// `migrateConversationTtsConfig(source)`.
pub fn migrate_tts_config(source: Option<&Value>) -> Value {
    if let Some(source) = source.filter(|value| synthesis_configured(value)) {
        return source.clone();
    }
    let record = source.and_then(Value::as_object);
    if let Some(record) = record
        && record.get("engine") == Some(&json!(REQUIRED))
        && binding_backup(record.get("providerSelectionMigration")).is_some()
    {
        return Value::Object(record.clone());
    }
    json!({
        "engine": REQUIRED,
        "providerSelectionMigration": {
            "version": 1,
            "backup": record.cloned().unwrap_or_default(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_providers_need_a_supported_name_and_a_model() {
        assert!(text_provider_configured(&json!("openai"), &json!("gpt-4o")));
        assert!(!text_provider_configured(&json!("openai"), &json!(" ")));
        assert!(!text_provider_configured(
            &json!("enjoyai"),
            &json!("gpt-4o")
        ));
        assert!(text_provider_configured(&json!("codex-acp"), &Value::Null));
        assert!(text_provider_configured(
            &json!("antigravity-acp"),
            &Value::Null
        ));
    }

    #[test]
    fn synthesis_needs_engine_model_and_voice() {
        let tts = json!({"engine": "openai", "model": "OpenAI/TTS-1", "voice": "alloy"});
        assert!(synthesis_configured(&tts));
        assert!(!synthesis_configured(
            &json!({"engine": "openai", "model": "x", "voice": "a"})
        ));
        assert!(!synthesis_configured(
            &json!({"engine": "openai", "model": "tts-1"})
        ));
        assert!(synthesis_configured(
            &json!({"engine": "azure", "model": "azure", "voice": "v"})
        ));
    }

    #[test]
    fn retired_hosts_are_matched_by_hostname() {
        assert!(is_retired_enjoy_url(&json!("https://api.enjoy.bot./v1")));
        assert!(is_retired_enjoy_url(&json!("https://api.getenjoyapp.com")));
        assert!(!is_retired_enjoy_url(&json!("https://notenjoy.bot")));
        assert!(!is_retired_enjoy_url(&json!("not a url")));
    }

    #[test]
    fn unconfigured_gpt_migrates_to_needs_selection_with_a_backup() {
        let source = json!({"engine": "nope", "model": "m"});
        let migrated = migrate_gpt_config(
            source.as_object().unwrap_or(&Map::new()),
            (&json!(REQUIRED), &json!("")),
        );
        assert_eq!(migrated["engine"], REQUIRED);
        assert_eq!(
            migrated["providerSelectionMigration"]["backup"]["engine"],
            "nope"
        );
        assert_eq!(
            migrate_chat_config(None, None, &Value::Null)["sttEngine"],
            REQUIRED
        );
    }
}
