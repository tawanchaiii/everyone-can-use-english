//! Media helpers shared by the namespaces that call ffmpeg: `src/main/ffmpeg.ts`
//! and `src/main/waveform.ts`. Other namespaces (audios, videos, recordings) call
//! [`ffmpeg::Ffmpeg`] directly, not through IPC.

pub mod audiowaveform;
pub mod binaries;
pub mod ffmpeg;
pub mod paths;
pub mod pitch;
pub mod wav;
pub mod waveform;
