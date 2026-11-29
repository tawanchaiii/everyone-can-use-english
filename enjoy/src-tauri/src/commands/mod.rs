//! One module per bridge namespace of `src/preload.ts`. Each `handle` answers the
//! channels its namespace owns and returns `None` for any other channel.

mod legacy_dicts;

pub mod acp;
pub mod app;
pub mod app_data;
pub mod app_settings;
pub mod audios;
pub mod bilingual;
pub mod blob;
pub mod cache_objects;
pub mod chat_agents;
pub mod chat_common;
pub mod chat_members;
pub mod chat_messages;
pub mod chats;
pub mod cloudflare_transcribe;
pub mod conversations;
pub mod db;
pub mod decompress;
pub mod dict;
pub mod documents;
pub mod downloads;
pub mod echogarden;
pub mod ffmpeg;
pub mod learning;
pub mod learning_asr;
pub mod local_study;
pub mod mdict;
pub mod media_access;
pub mod media_records;
pub mod messages;
pub mod notes;
pub mod pronunciation_assessments;
pub mod recordings;
pub mod segments;
pub mod sequelize;
pub mod speeches;
pub mod system;
pub mod transcriptions;
pub mod translation_engine;
pub mod user_settings;
pub mod videos;
pub mod views;
pub mod waveforms;
pub mod window;
pub mod youtube;
