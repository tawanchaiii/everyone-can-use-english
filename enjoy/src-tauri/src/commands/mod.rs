//! One module per bridge namespace of `src/preload.ts`. Each `handle` answers the
//! channels its namespace owns and returns `None` for any other channel.

pub mod app;
pub mod app_settings;
pub mod bilingual;
pub mod cache_objects;
pub mod chat_agents;
pub mod chat_common;
pub mod chat_members;
pub mod chat_messages;
pub mod chats;
pub mod conversations;
pub mod db;
pub mod decompress;
pub mod dict;
pub mod documents;
pub mod ffmpeg;
mod legacy_dicts;
pub mod local_study;
pub mod mdict;
pub mod messages;
pub mod notes;
pub mod segments;
pub mod sequelize;
pub mod system;
pub mod transcriptions;
pub mod user_settings;
pub mod waveforms;
pub mod window;
