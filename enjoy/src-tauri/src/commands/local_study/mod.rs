//! `localStudy` namespace: vocabulary meanings, stories and reviews
//! (`src/main/db/handlers/local-study-handler.ts`, `src/main/db/local-study-repository.ts`,
//! `src/main/db/local-study-models.ts`). Rows are scoped by the connected profile id, which
//! the Electron handler received from `db-connect` as `profileId`.

mod text;

use crate::backend::Backend;
use crate::db::rows::{self, Column, Kind, Model};
use crate::ipc::{IpcResult, json};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::future::Future;
use text::{js_string, normalize_extraction, sanitize_story, trim, truthy};
use turso::Connection;

const fn col(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

const STORY: Model = Model {
    table: "local_stories",
    columns: &[
        col("id", "id", Kind::Text),
        col("profileId", "profile_id", Kind::Text),
        col("sourceKey", "source_key", Kind::Text),
        col("title", "title", Kind::Text),
        col("content", "content", Kind::Text),
        col("url", "url", Kind::Text),
        col("html", "html", Kind::Text),
        col("metadata", "metadata", Kind::Json),
        col("extraction", "extraction", Kind::Json),
        col("extracted", "extracted", Kind::Bool),
        col("starred", "starred", Kind::Bool),
        col("provenance", "provenance", Kind::Json),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const MEANING: Model = Model {
    table: "local_meanings",
    columns: &[
        col("id", "id", Kind::Text),
        col("profileId", "profile_id", Kind::Text),
        col("lookupKey", "lookup_key", Kind::Text),
        col("word", "word", Kind::Text),
        col("lemma", "lemma", Kind::Text),
        col("pronunciation", "pronunciation", Kind::Text),
        col("pos", "pos", Kind::Text),
        col("definition", "definition", Kind::Text),
        col("translation", "translation", Kind::Text),
        col("lookups", "lookups", Kind::Json),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const REVIEW: Model = Model {
    table: "local_reviews",
    columns: &[
        col("id", "id", Kind::Text),
        col("profileId", "profile_id", Kind::Text),
        col("meaningId", "meaning_id", Kind::Text),
        col("status", "status", Kind::Text),
        col("dueAt", "due_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

type Fields = Map<String, Value>;

const CHANNELS: [&str; 10] = [
    "local-study-stories-list",
    "local-study-stories-get",
    "local-study-stories-create",
    "local-study-stories-update",
    "local-study-stories-destroy",
    "local-study-stories-set-starred",
    "local-study-meanings-list",
    "local-study-meanings-upsert",
    "local-study-meanings-replace-story",
    "local-study-reviews-set",
];

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !CHANNELS.contains(&channel) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    let id = || js_string_or_empty(arg(0));
    let connected = backend
        .connected()
        .await
        .map_err(|_| "Local study data is not connected".to_string())?;
    let conn = connected.db.conn()?;
    let profile = connected.profile_id.as_str();
    let repo = Repo {
        conn: &conn,
        profile,
    };
    match channel {
        "local-study-stories-list" => repo.list_stories(arg(0)).await,
        "local-study-stories-get" => repo.story_json(&id()).await,
        "local-study-stories-create" => repo.create_story(arg(0)).await,
        "local-study-stories-update" => repo.update_story(&id(), arg(1)).await,
        "local-study-stories-destroy" => repo.destroy_story(&id()).await,
        "local-study-stories-set-starred" => repo.set_starred(&id(), arg(1)).await,
        "local-study-meanings-list" => repo.list_meanings(arg(0)).await,
        "local-study-meanings-upsert" => repo.upsert_meaning(arg(0)).await,
        "local-study-meanings-replace-story" => repo.replace_story(&id(), arg(1)).await,
        _ => repo.set_review(&id(), arg(1)).await,
    }
}

fn js_string_or_empty(value: &Value) -> String {
    if value.is_null() {
        String::new()
    } else {
        js_string(value)
    }
}

fn iso(date: DateTime<Utc>) -> String {
    date.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn error<T>(message: &str) -> Result<T, String> {
    Err(message.to_string())
}

/// A violated unique index is Sequelize's `Validation error`.
fn write_error(message: String) -> String {
    if message.to_lowercase().contains("unique") {
        "Validation error".into()
    } else {
        message
    }
}

/// `new Date(text)` for the spellings the renderer sends: RFC 3339, a bare date (UTC) or a
/// date-time without offset (local time).
/// shortcut: other spellings `Date.parse` accepts (RFC 2822, "March 1, 2026") are rejected; add them if a caller sends one.
fn parse_js_date(text: &str) -> Option<DateTime<Utc>> {
    let text = trim(text);
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.with_timezone(&Utc));
    }
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return day.and_hms_opt(0, 0, 0).map(|naive| naive.and_utc());
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(|date| date.with_timezone(&Utc))
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => trim(text).parse().ok(),
        _ => None,
    }
    .filter(|n| *n != 0.0 && !n.is_nan())
}

/// `pageParams`
fn page_params(params: &Value) -> (i64, i64) {
    let page = number(params.get("page")).unwrap_or(1.0).trunc().max(1.0);
    let items = number(params.get("items"))
        .unwrap_or(20.0)
        .trunc()
        .clamp(1.0, 100.0);
    (page as i64, items as i64)
}

/// `makePage`: the payload keys, then `page`, `next` and `last`.
fn make_page(mut payload: Fields, count: i64, page: i64, items: i64) -> Value {
    let last = ((count + items - 1) / items).max(1);
    payload.insert("page".into(), page.into());
    payload.insert(
        "next".into(),
        if page < last {
            (page + 1).into()
        } else {
            Value::Null
        },
    );
    payload.insert("last".into(), last.into());
    Value::Object(payload)
}

fn str_of<'a>(fields: &'a Fields, key: &str) -> &'a str {
    fields.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `toStory`: stored attributes in the renderer's shape.
fn story_json(row: &Fields) -> Fields {
    let non_empty = |key: &str| Value::String(str_of(row, key).to_string());
    let mut out = Fields::new();
    out.insert("id".into(), row["id"].clone());
    out.insert("url".into(), non_empty("url"));
    out.insert("title".into(), row["title"].clone());
    out.insert("content".into(), row["content"].clone());
    out.insert("html".into(), non_empty("html"));
    out.insert(
        "metadata".into(),
        if truthy(row.get("metadata")) {
            row["metadata"].clone()
        } else {
            Value::Object(Fields::new())
        },
    );
    if truthy(row.get("extraction")) {
        out.insert(
            "extraction".into(),
            normalize_extraction(row.get("extraction")),
        );
    }
    out.insert("extracted".into(), truthy(row.get("extracted")).into());
    out.insert("starred".into(), truthy(row.get("starred")).into());
    out.insert(
        "provenance".into(),
        if truthy(row.get("provenance")) {
            row["provenance"].clone()
        } else {
            serde_json::json!({"source": "legacy"})
        },
    );
    out.insert("createdAt".into(), row["createdAt"].clone());
    out.insert("updatedAt".into(), row["updatedAt"].clone());
    out
}

/// What a lookup stores in `lookups`: the fields the renderer sent, without the provider meaning.
fn saved_lookup(lookup: &Value) -> Value {
    let mut out = Fields::new();
    if truthy(lookup.get("id")) {
        out.insert("id".into(), lookup["id"].clone());
    }
    out.insert("word".into(), lookup["word"].clone());
    out.insert("context".into(), lookup["context"].clone());
    for key in ["contextTranslation", "status", "createdAt", "updatedAt"] {
        if truthy(lookup.get(key)) {
            out.insert(key.into(), lookup[key].clone());
        }
    }
    Value::Object(out)
}

fn lookup_key(lookup: &Value) -> String {
    let word = trim(lookup["word"].as_str().unwrap_or_default()).to_lowercase();
    let context = trim(lookup["context"].as_str().unwrap_or_default());
    Sha256::digest(format!("{word}\n{context}").as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn validate_lookup(lookup: &Value) -> Result<(), String> {
    let has_text = |key: &str| {
        lookup
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !trim(text).is_empty())
    };
    let meaning = lookup.get("meaning");
    if has_text("word")
        && has_text("context")
        && meaning.is_some_and(|m| m.is_object() || m.is_array())
    {
        Ok(())
    } else {
        error("A lookup with a provider meaning is required")
    }
}

fn trimmed_or_null(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_str).map(trim) {
        Some(text) if !text.is_empty() => text.into(),
        _ => Value::Null,
    }
}

/// The primary subtag a word is filed under (ADR-033): `zh-CN` and `zh-HK` both list as `zh`.
fn language_key(value: Option<&Value>) -> Option<String> {
    let code = value.and_then(Value::as_str)?.split(['-', '_']).next()?;
    let key = trim(code).to_ascii_lowercase();
    (!key.is_empty()).then_some(key)
}

/// The language of a word saved without one, from its script.
// shortcut: any other script counts as English, the only language Enjoy taught before ADR-033;
// an older Spanish word lists as English until it is saved again from a Spanish source.
fn script_language(word: &str) -> &'static str {
    let has = |ranges: &[std::ops::RangeInclusive<char>]| {
        word.chars()
            .any(|c| ranges.iter().any(|range| range.contains(&c)))
    };
    if has(&['\u{3040}'..='\u{309F}', '\u{30A0}'..='\u{30FF}']) {
        "ja"
    } else if has(&[
        '\u{1100}'..='\u{11FF}',
        '\u{3130}'..='\u{318F}',
        '\u{AC00}'..='\u{D7AF}',
    ]) {
        "ko"
    } else if has(&[
        '\u{3400}'..='\u{4DBF}',
        '\u{4E00}'..='\u{9FFF}',
        '\u{F900}'..='\u{FAFF}',
        '\u{20000}'..='\u{3134F}',
    ]) {
        "zh"
    } else {
        "en"
    }
}

/// `BEGIN` ... `COMMIT`, or `ROLLBACK` when the work fails.
async fn transaction<T>(
    conn: &Connection,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    rows::execute(conn, "BEGIN", vec![]).await?;
    match work.await {
        Ok(value) => {
            rows::execute(conn, "COMMIT", vec![]).await?;
            Ok(value)
        }
        Err(message) => {
            let _ = rows::execute(conn, "ROLLBACK", vec![]).await;
            Err(message)
        }
    }
}

struct Repo<'a> {
    conn: &'a Connection,
    profile: &'a str,
}

impl Repo<'_> {
    async fn fetch(
        &self,
        model: &Model,
        clause: &str,
        mut params: Vec<turso::Value>,
    ) -> Result<Option<Fields>, String> {
        params.insert(0, self.profile.into());
        let sql = format!(
            "SELECT {} FROM `{}` WHERE `profile_id` = ? AND {clause} LIMIT 1",
            model.select_list(),
            model.table
        );
        Ok(rows::query_rows(self.conn, &sql, params)
            .await?
            .first()
            .map(|row| model.to_json(row)))
    }

    async fn count(
        &self,
        model: &Model,
        clause: &str,
        params: Vec<turso::Value>,
    ) -> Result<i64, String> {
        let sql = format!("SELECT count(*) FROM `{}` WHERE {clause}", model.table);
        Ok(rows::query_scalar(self.conn, &sql, params)
            .await?
            .and_then(|value| value.as_i64())
            .unwrap_or(0))
    }

    async fn insert(&self, model: &Model, data: &Fields) -> Result<(), String> {
        let columns: Vec<&Column> = model.columns.iter().collect();
        let names: Vec<String> = columns.iter().map(|c| format!("`{}`", c.column)).collect();
        let sql = format!(
            "INSERT INTO `{}` ({}) VALUES ({})",
            model.table,
            names.join(", "),
            vec!["?"; columns.len()].join(", ")
        );
        let values = columns
            .iter()
            .map(|c| rows::encode(data.get(c.attr).unwrap_or(&Value::Null), c.kind))
            .collect();
        rows::execute(self.conn, &sql, values)
            .await
            .map(|_| ())
            .map_err(write_error)
    }

    /// Sequelize `instance.update(values)`: only attributes whose value differs are written,
    /// and `updatedAt` moves only when something did. Returns the instance as it is afterwards.
    async fn update(
        &self,
        model: &Model,
        mut data: Fields,
        values: Vec<(&str, Value)>,
    ) -> Result<Fields, String> {
        let mut changed = Vec::new();
        for (attr, value) in values {
            if data.get(attr) != Some(&value) {
                data.insert(attr.into(), value);
                changed.push(attr);
            }
        }
        if changed.is_empty() {
            return Ok(data);
        }
        let now = Utc::now();
        data.insert("updatedAt".into(), iso(now).into());
        let (mut sets, mut params) = (Vec::new(), Vec::new());
        for attr in changed.into_iter().chain(["updatedAt"]) {
            if let Some(column) = model.column(attr) {
                sets.push(format!("`{}` = ?", column.column));
                params.push(rows::encode(&data[attr], column.kind));
            }
        }
        params.push(str_of(&data, "id").into());
        let sql = format!(
            "UPDATE `{}` SET {} WHERE `id` = ?",
            model.table,
            sets.join(", ")
        );
        rows::execute(self.conn, &sql, params)
            .await
            .map_err(write_error)?;
        Ok(data)
    }

    async fn require_story(&self, id: &str) -> Result<Fields, String> {
        self.fetch(&STORY, "`id` = ?", vec![id.into()])
            .await?
            .map_or_else(|| error("Local story not found"), Ok)
    }

    async fn story_json(&self, id: &str) -> IpcResult {
        json(story_json(&self.require_story(id).await?))
    }

    async fn list_stories(&self, params: &Value) -> IpcResult {
        let (page, items) = page_params(params);
        let mut clauses = vec!["`profile_id` = ?".to_string()];
        let mut args: Vec<turso::Value> = vec![self.profile.into()];
        if let Some(starred) = params.get("starred").and_then(Value::as_bool) {
            clauses.push("`starred` = ?".into());
            args.push(i64::from(starred).into());
        }
        if let Some(query) = params
            .get("query")
            .and_then(Value::as_str)
            .map(trim)
            .filter(|query| !query.is_empty())
        {
            clauses.push("(`title` LIKE ? OR `content` LIKE ?)".into());
            args.extend([format!("%{query}%").into(), format!("%{query}%").into()]);
        }
        let clause = clauses.join(" AND ");
        let count = self.count(&STORY, &clause, args.clone()).await?;
        let sql = format!(
            "SELECT {} FROM `local_stories` WHERE {clause} ORDER BY `updated_at` DESC, `id` ASC LIMIT {items} OFFSET {}",
            STORY.select_list(),
            (page - 1) * items
        );
        let stories = rows::query_rows(self.conn, &sql, args)
            .await?
            .iter()
            .map(|row| Value::Object(story_json(&STORY.to_json(row))))
            .collect();
        let mut payload = Fields::new();
        payload.insert("stories".into(), Value::Array(stories));
        Ok(make_page(payload, count, page, items))
    }

    async fn create_story(&self, input: &Value) -> IpcResult {
        let story = sanitize_story(input, None);
        if story.title.is_empty() || story.content.is_empty() {
            return error("A local story needs a title and content");
        }
        if let Some(key) = &story.source_key
            && let Some(existing) = self
                .fetch(&STORY, "`source_key` = ?", vec![key.as_str().into()])
                .await?
        {
            return json(story_json(&existing));
        }
        let id = if truthy(input.get("id")) {
            js_string(&input["id"])
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        let now = iso(Utc::now());
        let mut data = Fields::new();
        for (attr, value) in [
            ("id", Value::from(id)),
            ("profileId", self.profile.into()),
            ("sourceKey", story.source_key.into()),
            ("title", story.title.into()),
            ("content", story.content.into()),
            ("url", story.url.into()),
            ("html", story.html.into()),
            ("metadata", Value::Object(story.metadata)),
            ("extraction", story.extraction),
            ("extracted", story.extracted.into()),
            ("starred", story.starred.into()),
            ("provenance", Value::Object(story.provenance)),
            ("createdAt", now.clone().into()),
            ("updatedAt", now.into()),
        ] {
            data.insert(attr.into(), value);
        }
        self.insert(&STORY, &data).await?;
        json(story_json(&data))
    }

    async fn update_story(&self, id: &str, input: &Value) -> IpcResult {
        let data = self.require_story(id).await?;
        let sanitized = sanitize_story(input, Some(&story_json(&data)));
        if sanitized.title.is_empty() || sanitized.content.is_empty() {
            return error("A local story needs a title and content");
        }
        let source_key = if input.get("url").is_none() {
            data["sourceKey"].clone()
        } else {
            sanitized.source_key.into()
        };
        let updated = self
            .update(
                &STORY,
                data,
                vec![
                    ("title", sanitized.title.into()),
                    ("content", sanitized.content.into()),
                    ("url", sanitized.url.into()),
                    ("html", sanitized.html.into()),
                    ("metadata", Value::Object(sanitized.metadata)),
                    ("extraction", sanitized.extraction),
                    ("extracted", sanitized.extracted.into()),
                    ("starred", sanitized.starred.into()),
                    ("provenance", Value::Object(sanitized.provenance)),
                    ("sourceKey", source_key),
                ],
            )
            .await?;
        json(story_json(&updated))
    }

    async fn set_starred(&self, id: &str, starred: &Value) -> IpcResult {
        let data = self.require_story(id).await?;
        let updated = self
            .update(
                &STORY,
                data,
                vec![("starred", truthy(Some(starred)).into())],
            )
            .await?;
        json(story_json(&updated))
    }

    /// `toMeaning`: the meaning with its review (a `new` one when none was set).
    async fn meaning_json(&self, row: &Fields) -> Result<Value, String> {
        let review = self
            .fetch(&REVIEW, "`meaning_id` = ?", vec![str_of(row, "id").into()])
            .await?;
        let mut out = Fields::new();
        out.insert("id".into(), row["id"].clone());
        out.insert("word".into(), row["word"].clone());
        for key in ["lemma", "pronunciation", "pos"] {
            if truthy(row.get(key)) {
                out.insert(key.into(), row[key].clone());
            }
        }
        for key in ["definition", "translation"] {
            out.insert(key.into(), str_of(row, key).into());
        }
        out.insert(
            "lookups".into(),
            if truthy(row.get("lookups")) {
                row["lookups"].clone()
            } else {
                Value::Array(Vec::new())
            },
        );
        out.insert(
            "review".into(),
            match review {
                Some(review) => review_json(&review),
                None => serde_json::json!({
                    "status": "new", "dueAt": null, "updatedAt": row["createdAt"],
                }),
            },
        );
        out.insert("createdAt".into(), row["createdAt"].clone());
        out.insert("updatedAt".into(), row["updatedAt"].clone());
        Ok(Value::Object(out))
    }

    /// A language the caller sent replaces the saved one; without it, the script decides
    /// only for a word that has no language yet.
    async fn set_language(
        &self,
        meaning_id: &str,
        word: &str,
        language: Option<&str>,
    ) -> Result<(), String> {
        let (verb, language) = match language {
            Some(language) => ("REPLACE", language),
            None => ("IGNORE", script_language(word)),
        };
        rows::execute(
            self.conn,
            &format!("INSERT OR {verb} INTO `local_meaning_languages` (`meaning_id`, `profile_id`, `language`) VALUES (?, ?, ?)"),
            vec![meaning_id.into(), self.profile.into(), language.into()],
        )
        .await
        .map(|_| ())
    }

    /// Words saved before ADR-033, or by the Electron app, get a language from their script.
    async fn label_unlabelled_meanings(&self) -> Result<(), String> {
        let sql = format!(
            "SELECT {} FROM `local_meanings` WHERE `profile_id` = ? AND `id` NOT IN (SELECT `meaning_id` FROM `local_meaning_languages`)",
            MEANING.select_list()
        );
        for row in rows::query_rows(self.conn, &sql, vec![self.profile.into()]).await? {
            let row = MEANING.to_json(&row);
            self.set_language(str_of(&row, "id"), str_of(&row, "word"), None)
                .await?;
        }
        Ok(())
    }

    async fn upsert_meaning_row(
        &self,
        lookup: &Value,
        story_id: Option<&str>,
        language: Option<&str>,
    ) -> Result<Fields, String> {
        validate_lookup(lookup)?;
        if let Some(story_id) = story_id {
            self.require_story(story_id).await?;
        }
        let key = lookup_key(lookup);
        let meaning = &lookup["meaning"];
        let word = if truthy(meaning.get("word")) {
            js_string(&meaning["word"])
        } else {
            js_string(&lookup["word"])
        };
        let text = |name: &str| {
            Value::from(trim(
                meaning
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ))
        };
        let values: Vec<(&str, Value)> = vec![
            ("word", trim(&word).into()),
            ("lemma", trimmed_or_null(meaning.get("lemma"))),
            (
                "pronunciation",
                trimmed_or_null(meaning.get("pronunciation")),
            ),
            ("pos", trimmed_or_null(meaning.get("pos"))),
            ("definition", text("definition")),
            ("translation", text("translation")),
            ("lookups", Value::Array(vec![saved_lookup(lookup)])),
        ];
        let existing = self
            .fetch(&MEANING, "`lookup_key` = ?", vec![key.as_str().into()])
            .await?;
        let record = match existing {
            Some(data) => self.update(&MEANING, data, values).await?,
            None => {
                let now = iso(Utc::now());
                let mut data = Fields::new();
                let id = if truthy(meaning.get("id")) {
                    js_string(&meaning["id"])
                } else {
                    uuid::Uuid::new_v4().to_string()
                };
                data.insert("id".into(), id.into());
                data.insert("profileId".into(), self.profile.into());
                data.insert("lookupKey".into(), key.into());
                for (attr, value) in values {
                    data.insert(attr.into(), value);
                }
                data.insert("createdAt".into(), now.clone().into());
                data.insert("updatedAt".into(), now.into());
                self.insert(&MEANING, &data).await?;
                data
            }
        };
        self.set_language(str_of(&record, "id"), str_of(&record, "word"), language)
            .await?;
        if let Some(story_id) = story_id {
            let meaning_id = str_of(&record, "id");
            let related = self
                .count(
                    &STORY_MEANING,
                    "`profile_id` = ? AND `story_id` = ? AND `meaning_id` = ?",
                    vec![self.profile.into(), story_id.into(), meaning_id.into()],
                )
                .await?;
            if related == 0 {
                let now = iso(Utc::now());
                let mut data = Fields::new();
                for (attr, value) in [
                    ("id", Value::from(uuid::Uuid::new_v4().to_string())),
                    ("profileId", self.profile.into()),
                    ("storyId", story_id.into()),
                    ("meaningId", meaning_id.into()),
                    ("createdAt", now.clone().into()),
                    ("updatedAt", now.into()),
                ] {
                    data.insert(attr.into(), value);
                }
                self.insert(&STORY_MEANING, &data).await?;
            }
        }
        Ok(record)
    }

    async fn upsert_meaning(&self, input: &Value) -> IpcResult {
        let lookup = input.get("lookup").unwrap_or(&Value::Null);
        let story_id = input
            .get("storyId")
            .filter(|id| truthy(Some(id)))
            .map(js_string);
        let language = language_key(input.get("language"));
        transaction(self.conn, async {
            let record = self
                .upsert_meaning_row(lookup, story_id.as_deref(), language.as_deref())
                .await?;
            self.meaning_json(&record).await
        })
        .await
    }

    async fn replace_story(&self, story_id: &str, input: &Value) -> IpcResult {
        let Some(Value::Array(lookups)) = input.get("lookups") else {
            return error("Cannot read properties of undefined (reading 'forEach')");
        };
        lookups.iter().try_for_each(validate_lookup)?;
        let language = language_key(input.get("language"));
        transaction(self.conn, async {
            let story = self.require_story(story_id).await?;
            let mut records = Vec::new();
            for lookup in lookups {
                records.push(
                    self.upsert_meaning_row(lookup, Some(story_id), language.as_deref())
                        .await?,
                );
            }
            let ids: Vec<&str> = records.iter().map(|record| str_of(record, "id")).collect();
            let mut clause = "`profile_id` = ? AND `story_id` = ?".to_string();
            let mut params: Vec<turso::Value> = vec![self.profile.into(), story_id.into()];
            if !ids.is_empty() {
                clause.push_str(&format!(
                    " AND `meaning_id` NOT IN ({})",
                    vec!["?"; ids.len()].join(", ")
                ));
                params.extend(ids.iter().map(|id| turso::Value::from(*id)));
            }
            rows::execute(
                self.conn,
                &format!("DELETE FROM `local_story_meanings` WHERE {clause}"),
                params,
            )
            .await?;
            let story = self
                .update(
                    &STORY,
                    story,
                    vec![
                        ("extraction", normalize_extraction(input.get("extraction"))),
                        ("extracted", true.into()),
                    ],
                )
                .await?;
            let mut meanings = Vec::new();
            for record in &records {
                meanings.push(self.meaning_json(record).await?);
            }
            json(serde_json::json!({ "story": story_json(&story), "meanings": meanings }))
        })
        .await
    }

    async fn list_meanings(&self, params: &Value) -> IpcResult {
        let (page, items) = page_params(params);
        let mut clauses = vec!["`profile_id` = ?".to_string()];
        let mut args: Vec<turso::Value> = vec![self.profile.into()];
        let text = |key: &str| {
            params
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
        };
        if let Some(query) = text("query").map(trim).filter(|query| !query.is_empty()) {
            clauses.push("(`word` LIKE ? OR `translation` LIKE ? OR `definition` LIKE ?)".into());
            args.extend(std::iter::repeat_n(
                turso::Value::from(format!("%{query}%")),
                3,
            ));
        }
        if let Some(story_id) = text("storyId") {
            clauses.push(
                "`id` IN (SELECT `meaning_id` FROM `local_story_meanings` WHERE `profile_id` = ? AND `story_id` = ?)"
                    .into(),
            );
            args.extend([self.profile.into(), story_id.into()]);
        }
        if let Some(language) = language_key(params.get("language")) {
            self.label_unlabelled_meanings().await?;
            clauses.push(
                "`id` IN (SELECT `meaning_id` FROM `local_meaning_languages` WHERE `profile_id` = ? AND `language` = ?)"
                    .into(),
            );
            args.extend([self.profile.into(), language.into()]);
        }
        let (status, due_before) = (text("status"), text("dueBefore"));
        if status.is_some() || due_before.is_some() {
            let mut inner =
                "SELECT `meaning_id` FROM `local_reviews` WHERE `profile_id` = ?".to_string();
            args.push(self.profile.into());
            if let Some(status) = status {
                inner.push_str(" AND `status` = ?");
                args.push(status.into());
            }
            if let Some(due_before) = due_before {
                let date = parse_js_date(due_before).ok_or("Invalid date")?;
                inner.push_str(" AND `due_at` <= ?");
                args.push(rows::format_sqlite_date(date).into());
            }
            clauses.push(format!("`id` IN ({inner})"));
        }
        let clause = clauses.join(" AND ");
        let count = self.count(&MEANING, &clause, args.clone()).await?;
        let sql = format!(
            "SELECT {} FROM `local_meanings` WHERE {clause} ORDER BY `updated_at` DESC, `id` ASC LIMIT {items} OFFSET {}",
            MEANING.select_list(),
            (page - 1) * items
        );
        let mut meanings = Vec::new();
        for row in rows::query_rows(self.conn, &sql, args).await? {
            meanings.push(self.meaning_json(&MEANING.to_json(&row)).await?);
        }
        let mut payload = Fields::new();
        payload.insert("meanings".into(), Value::Array(meanings));
        Ok(make_page(payload, count, page, items))
    }

    async fn set_review(&self, meaning_id: &str, input: &Value) -> IpcResult {
        let status = input
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !["new", "learning", "known"].contains(&status) {
            return error("Review status is invalid");
        }
        if self
            .fetch(&MEANING, "`id` = ?", vec![meaning_id.into()])
            .await?
            .is_none()
        {
            return error("Local meaning not found");
        }
        let due_at = match input.get("dueAt").filter(|due| truthy(Some(due))) {
            Some(due) => match parse_js_date(&js_string(due)) {
                Some(date) => Value::String(iso(date)),
                None => return error("Review due date is invalid"),
            },
            None => Value::Null,
        };
        let existing = self
            .fetch(&REVIEW, "`meaning_id` = ?", vec![meaning_id.into()])
            .await?;
        let review = match existing {
            Some(review) => review,
            None => {
                let now = iso(Utc::now());
                let mut data = Fields::new();
                for (attr, value) in [
                    ("id", Value::from(uuid::Uuid::new_v4().to_string())),
                    ("profileId", self.profile.into()),
                    ("meaningId", meaning_id.into()),
                    ("status", status.into()),
                    ("dueAt", due_at.clone()),
                    ("createdAt", now.clone().into()),
                    ("updatedAt", now.into()),
                ] {
                    data.insert(attr.into(), value);
                }
                self.insert(&REVIEW, &data).await?;
                data
            }
        };
        let review = self
            .update(
                &REVIEW,
                review,
                vec![("status", status.into()), ("dueAt", due_at)],
            )
            .await?;
        json(review_json(&review))
    }

    async fn destroy_story(&self, id: &str) -> IpcResult {
        transaction(self.conn, async {
            self.require_story(id).await?;
            let related = rows::query_rows(
                self.conn,
                "SELECT `meaning_id` FROM `local_story_meanings` WHERE `profile_id` = ? AND `story_id` = ?",
                vec![self.profile.into(), id.into()],
            )
            .await?;
            let meaning_ids: Vec<String> = related
                .iter()
                .filter_map(|row| match row.first() {
                    Some((_, turso::Value::Text(text))) => Some(text.clone()),
                    _ => None,
                })
                .collect();
            rows::execute(
                self.conn,
                "DELETE FROM `local_story_meanings` WHERE `profile_id` = ? AND `story_id` = ?",
                vec![self.profile.into(), id.into()],
            )
            .await?;
            rows::execute(
                self.conn,
                "DELETE FROM `local_stories` WHERE `id` = ?",
                vec![id.into()],
            )
            .await?;
            for meaning_id in meaning_ids {
                let remaining = self
                    .count(
                        &STORY_MEANING,
                        "`profile_id` = ? AND `meaning_id` = ?",
                        vec![self.profile.into(), meaning_id.as_str().into()],
                    )
                    .await?;
                if remaining == 0 {
                    for sql in [
                        "DELETE FROM `local_reviews` WHERE `meaning_id` = ? AND `profile_id` = ?",
                        "DELETE FROM `local_meaning_languages` WHERE `meaning_id` = ? AND `profile_id` = ?",
                        "DELETE FROM `local_meanings` WHERE `id` = ? AND `profile_id` = ?",
                    ] {
                        let params = vec![meaning_id.as_str().into(), self.profile.into()];
                        rows::execute(self.conn, sql, params).await?;
                    }
                }
            }
            Ok(Value::Null)
        })
        .await
    }
}

const STORY_MEANING: Model = Model {
    table: "local_story_meanings",
    columns: &[
        col("id", "id", Kind::Text),
        col("profileId", "profile_id", Kind::Text),
        col("storyId", "story_id", Kind::Text),
        col("meaningId", "meaning_id", Kind::Text),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

fn review_json(review: &Fields) -> Value {
    serde_json::json!({
        "status": review["status"],
        "dueAt": review["dueAt"],
        "updatedAt": review["updatedAt"],
    })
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

        async fn save(&self, word: &str, language: Option<&str>) {
            let mut input = json!({"lookup": {
                "word": word, "context": "a sentence", "meaning": {"definition": "x"},
            }});
            if let Some(language) = language {
                input["language"] = json!(language);
            }
            self.call("local-study-meanings-upsert", vec![input])
                .await
                .unwrap();
        }

        async fn words(&self, params: Value) -> Vec<String> {
            let page = self
                .call("local-study-meanings-list", vec![params])
                .await
                .unwrap();
            let mut words: Vec<String> = page["meanings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|meaning| meaning["word"].as_str().unwrap().to_string())
                .collect();
            words.sort();
            words
        }

        /// Forget every saved language, as in a database from before ADR-033.
        async fn forget_languages(&self) {
            let conn = self.backend.connected().await.unwrap().db.conn().unwrap();
            rows::execute(&conn, "DELETE FROM `local_meaning_languages`", vec![])
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn vocabulary_lists_one_learning_language_at_a_time() {
        let library = Library::open().await;
        library.save("hello", Some("en-US")).await;
        library.save("建议", Some("zh-CN")).await;
        assert_eq!(library.words(json!({"language": "en-GB"})).await, ["hello"]);
        assert_eq!(library.words(json!({"language": "zh-CN"})).await, ["建议"]);
        assert_eq!(library.words(json!({})).await, ["hello", "建议"]);
    }

    #[tokio::test]
    async fn words_saved_without_a_language_are_filed_by_their_script() {
        let library = Library::open().await;
        for word in ["book", "学习", "ありがとう", "사랑"] {
            library.save(word, None).await;
        }
        library.forget_languages().await;
        assert_eq!(library.words(json!({"language": "en"})).await, ["book"]);
        assert_eq!(library.words(json!({"language": "zh"})).await, ["学习"]);
        assert_eq!(
            library.words(json!({"language": "ja"})).await,
            ["ありがとう"]
        );
        assert_eq!(library.words(json!({"language": "ko"})).await, ["사랑"]);
    }

    #[tokio::test]
    async fn a_language_the_caller_sends_replaces_the_script_guess() {
        let library = Library::open().await;
        library.save("OK", None).await;
        library.save("OK", Some("zh-CN")).await;
        assert!(library.words(json!({"language": "en"})).await.is_empty());
        assert_eq!(library.words(json!({"language": "zh"})).await, ["OK"]);
        library.save("OK", None).await;
        assert_eq!(library.words(json!({"language": "zh"})).await, ["OK"]);
    }
}
