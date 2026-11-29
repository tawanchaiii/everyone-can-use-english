//! `echogarden` namespace (`EchogardenWrapper.registerIpcHandlers` in `src/main/echogarden.ts`),
//! built on the Rust DTW alignment (`src/alignment`, W5.1).
//!
//! Gone with ADR-004: the whisper recognition engines. `echogarden-recognize` rejects and
//! `echogarden-check` answers `{ success: false, log }` with the error Electron gives when the
//! engine cannot start (for whisper.cpp: `spawn <path> ENOENT`). Only the `dtw` alignment engine
//! exists; `isolate` (source separation) and language detection are not ported. `align` returns
//! `timeline`, `wordTimeline`, `transcript` and `language`, not the raw audio echogarden also
//! hands back (nothing in `src/renderer` reads it).

use super::blob;
use crate::alignment::{self, Entry};
use crate::backend::Backend;
use crate::ipc::IpcResult;
use crate::media::{binaries, paths::MediaPaths};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const NO_OPTIONS: &str = "No config options provided";
const CHECK_TRANSCRIPT: &str = "And so my fellow Americans ask not what your country can do for you ask what you can do for your country.";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !channel.starts_with("echogarden-") {
        return None;
    }
    let paths = MediaPaths::from_backend(backend);
    let args = args.to_vec();
    let channel = channel.to_string();
    Some(
        tauri::async_runtime::spawn_blocking(move || run(&channel, &args, paths))
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result),
    )
}

fn run(channel: &str, args: &[Value], paths: Result<MediaPaths, String>) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    match channel {
        "echogarden-align" => align(arg(0), arg(1), arg(2)),
        "echogarden-align-segments" => align_segments(&paths?, arg(0), arg(1), arg(2)),
        "echogarden-word-to-sentence-timeline" => word_to_sentence_timeline(arg(0), arg(1), arg(2)),
        "echogarden-transcode" => transcode(&paths?, arg(0), arg(1)),
        "echogarden-recognize" => {
            let options = arg(1);
            if !truthy(options) {
                return Err(NO_OPTIONS.into());
            }
            Err(recognition_unavailable(options))
        }
        "echogarden-check" => {
            let options = if truthy(arg(0)) {
                arg(0).clone()
            } else {
                json!({ "engine": "whisper" })
            };
            Ok(json!({ "success": false, "log": recognition_unavailable(&options) }))
        }
        "echogarden-check-align" => Ok(check_align(arg(0))),
        "echogarden-get-packages-dir" => packages_dir(),
        _ => Err(super::super::ipc::not_ported(channel)),
    }
}

/// JavaScript truthiness of an options argument.
fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

/// What `recognize` rejects with once whisper is gone (ADR-004).
fn recognition_unavailable(options: &Value) -> String {
    if options.get("engine").and_then(Value::as_str) == Some("whisper.cpp") {
        // The wrapper points whisper.cpp at the executable it shipped next to the app.
        let executable = options
            .pointer("/whisperCpp/executablePath")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| Some(exe.parent()?.join("lib").join("whisper").join("main")))
            })
            .unwrap_or_default();
        return format!("spawn {} ENOENT", executable.display());
    }
    "Whisper recognition is not available: the local whisper engines were removed from this build. Use the local transcription server."
        .into()
}

enum Source {
    Path(String),
    Bytes(Vec<u8>),
}

fn source(value: &Value, paths: Option<&MediaPaths>) -> Result<Source, String> {
    match value {
        Value::String(text) => Ok(Source::Path(match paths {
            Some(paths) => paths.enjoy_url_to_path(text)?,
            None => text.clone(),
        })),
        Value::Object(_) | Value::Array(_) => blob::decode(value)
            .map(Source::Bytes)
            .ok_or_else(|| "Received an invalid input audio data type.".into()),
        _ => Err("Received an invalid input audio data type.".into()),
    }
}

/// `FFMpegTranscoder.decodeToChannels`: ffmpeg decodes to a 32-bit float WAV, at `rate` when
/// given, keeping the channels the input has.
struct Decoded {
    channels: Vec<Vec<f32>>,
    rate: usize,
}

fn decode(input: &Source, rate: Option<usize>) -> Result<Decoded, String> {
    let mut command = Command::new(binaries::ffmpeg()?);
    match input {
        Source::Path(path) => {
            if !Path::new(path).exists() {
                return Err(format!("Audio file was not found: {path}"));
            }
            command.args(["-i", path]);
        }
        Source::Bytes(_) => {
            command.args(["-i", "-"]);
        }
    }
    command.args(["-map", "a", "-c:a", "pcm_f32le", "-f:a", "wav"]);
    if let Some(rate) = rate {
        command.args(["-ar", &rate.to_string()]);
    }
    command
        .args(["-y", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg has no stdin")?;
    let bytes = match input {
        Source::Bytes(bytes) => bytes.clone(),
        Source::Path(_) => Vec::new(),
    };
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(format!(
            "ffmpeg exited with code {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    parse_float_wav(&output.stdout)
}

fn parse_float_wav(bytes: &[u8]) -> Result<Decoded, String> {
    let le16 = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let le32 = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let bad = || "Not a valid wave file.".to_string();
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(bad());
    }
    let (mut at, mut format, mut data) = (12, None, None);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = le32(at + 4).ok_or_else(bad)? as usize;
        at += 8;
        let end = at.saturating_add(size).min(bytes.len());
        match id {
            b"fmt " => {
                format = Some((le16(at + 2).ok_or_else(bad)?, le32(at + 4).ok_or_else(bad)?))
            }
            b"data" => data = Some(&bytes[at..end]),
            _ => {}
        }
        at = end;
    }
    let ((channels, rate), data) = format.zip(data).ok_or_else(bad)?;
    let channels = usize::from(channels).max(1);
    let samples: Vec<f32> = data
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let frames = samples.len() / channels;
    Ok(Decoded {
        channels: (0..channels)
            .map(|c| (0..frames).map(|i| samples[i * channels + c]).collect())
            .collect(),
        rate: rate as usize,
    })
}

/// `extendDeep(defaultAlignmentOptions, options)`, the parts the dtw engine reads.
struct AlignOptions {
    language: String,
    crop: bool,
}

fn align_options(options: &Value) -> Result<AlignOptions, String> {
    if !truthy(options) {
        return Err(NO_OPTIONS.into());
    }
    if let Some(engine) = options.get("engine").and_then(Value::as_str)
        && engine != "dtw"
    {
        return Err(format!(
            "Engine '{engine}' is not available: only the dtw alignment engine is ported (ADR-004)"
        ));
    }
    if truthy(options.get("isolate").unwrap_or(&Value::Null)) {
        return Err("Source separation (isolate) is not ported.".into());
    }
    let language = options
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .ok_or("Language detection is not ported: pass options.language.")?;
    Ok(AlignOptions {
        language: language.to_string(),
        crop: options.get("crop").and_then(Value::as_bool).unwrap_or(true),
    })
}

/// A timeline as JSON the way echogarden's objects look.
fn timeline_json(entries: &[Entry]) -> Value {
    fn prune(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(prune),
            Value::Object(map) => {
                // Phones have no `timeline`; a token without phones keeps an empty one.
                if map.get("type") == Some(&json!("phone"))
                    && map.get("timeline").is_some_and(|t| t == &json!([]))
                {
                    map.remove("timeline");
                }
                // `undefined` offsets are absent keys in echogarden's JSON.
                map.retain(|key, value| !(key.contains("Offset") && value.is_null()));
                map.values_mut().for_each(prune);
            }
            _ => {}
        }
    }
    let mut value = serde_json::to_value(entries).unwrap_or(Value::Null);
    prune(&mut value);
    value
}

/// The pronunciation handler's `align`: the WAV file's words, no cropping (`crop: false`).
pub fn timed_words(
    wav: &str,
    transcript: &str,
    language: &str,
) -> Result<Vec<crate::pronunciation::score::TimedWord>, String> {
    let decoded = decode(&Source::Path(wav.to_string()), None)?;
    let samples = alignment::to_16k_mono(&decoded.channels, decoded.rate)?;
    Ok(
        alignment::align_full(&samples, transcript, language, false)?
            .word_timeline
            .into_iter()
            .map(|word| crate::pronunciation::score::TimedWord {
                text: word.text,
                start_time: word.start_time,
                end_time: word.end_time,
            })
            .collect(),
    )
}

fn align(input: &Value, transcript: &Value, options: &Value) -> IpcResult {
    let options = align_options(options)?;
    let transcript = transcript.as_str().ok_or("Transcript must be a string.")?;
    let decoded = decode(&source(input, None)?, None)?;
    let samples = alignment::to_16k_mono(&decoded.channels, decoded.rate)?;
    let aligned = alignment::align_full(&samples, transcript, &options.language, options.crop)?;
    Ok(json!({
        "timeline": timeline_json(&aligned.timeline),
        "wordTimeline": timeline_json(&aligned.word_timeline),
        "transcript": transcript,
        "language": aligned.language,
    }))
}

fn align_segments(
    paths: &MediaPaths,
    input: &Value,
    timeline: &Value,
    options: &Value,
) -> IpcResult {
    let options = align_options(options)?;
    let segments = timeline
        .as_array()
        .ok_or("Segment timeline must be an array.")?
        .iter()
        .map(|entry| {
            let text = entry.get("text").and_then(Value::as_str);
            let time = |name: &str| entry.get(name).and_then(Value::as_f64);
            Ok((
                text.ok_or("Segment entries need text.")?.to_string(),
                time("startTime").ok_or("Segment entries need startTime.")?,
                time("endTime").ok_or("Segment entries need endTime.")?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    // `ensureRawAudio(input, 16000)`: ffmpeg resamples and the first channel is used.
    let mut decoded = decode(&source(input, Some(paths))?, Some(alignment::SAMPLE_RATE))?;
    let samples = decoded.channels.swap_remove(0);
    let words = alignment::align_segments(&samples, &segments, &options.language, options.crop)?;
    Ok(timeline_json(&words))
}

/// The handler flattens segments into their sentences.
fn word_to_sentence_timeline(words: &Value, transcript: &Value, language: &Value) -> IpcResult {
    let words: Vec<Entry> =
        serde_json::from_value(words.clone()).map_err(|error| error.to_string())?;
    let transcript = transcript.as_str().ok_or("Transcript must be a string.")?;
    let language = language
        .as_str()
        .ok_or("Cannot read properties of undefined (reading 'split')")?;
    let short = language.split('-').next().unwrap_or_default();
    let segments = alignment::word_timeline_to_segments(&words, transcript, short)?;
    let sentences: Vec<Entry> = segments
        .into_iter()
        .flat_map(|segment| segment.timeline)
        .collect();
    Ok(timeline_json(&sentences))
}

/// 16-bit PCM WAV, `encodeRawAudioToWave`: truncating conversion, canonical 44-byte header.
pub fn encode_wave(channels: &[Vec<f32>], rate: usize) -> Result<Vec<u8>, String> {
    if channels.is_empty() || channels.len() > 2 {
        return Err("Only mono and stereo audio can be transcoded.".into());
    }
    let frames = channels[0].len();
    let count = channels.len();
    let data =
        u32::try_from(frames * count * 2).map_err(|_| "The audio is too long for a WAV file.")?;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());
    out.extend_from_slice(&(rate as u32).to_le_bytes());
    out.extend_from_slice(&((rate * count * 2) as u32).to_le_bytes());
    out.extend_from_slice(&((count * 2) as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for i in 0..frames {
        for channel in channels {
            let sample = (f64::from(channel[i]) * 32768.0).clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    Ok(out)
}

/// `echogarden.transcode`: the file at `url` as 16 kHz WAV in the cache folder, as an `enjoy://` URL.
pub fn transcode_to_cache(
    paths: &MediaPaths,
    url: &str,
    rate: Option<usize>,
) -> Result<String, String> {
    let rate = rate
        .filter(|rate| *rate > 0)
        .unwrap_or(alignment::SAMPLE_RATE);
    let decoded = decode(&Source::Path(paths.enjoy_url_to_path(url)?), Some(rate))?;
    let wave = encode_wave(&decoded.channels, decoded.rate)?;
    let name = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let output = paths.cache()?.join(format!("{name}.wav"));
    std::fs::write(&output, wave).map_err(|error| error.to_string())?;
    Ok(paths.path_to_enjoy_url(&output.to_string_lossy()))
}

fn transcode(paths: &MediaPaths, url: &Value, rate: &Value) -> IpcResult {
    let url = url
        .as_str()
        .ok_or("Cannot read properties of undefined (reading 'replace')")?;
    let rate = rate.as_f64().map(|rate| rate as usize);
    Ok(Value::String(transcode_to_cache(paths, url, rate)?))
}

/// `ensureAndGetPackagesDir`: echogarden's own data folder, created on demand.
fn packages_dir() -> IpcResult {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or("The home folder is unknown")?;
    let base = if cfg!(windows) {
        home.join("AppData").join("Local")
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else {
        home.join(".local").join("share")
    };
    let dir = base.join("echogarden").join("packages");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(Value::String(dir.to_string_lossy().into_owned()))
}

/// The folder `samples/jfk.wav` ships in.
fn sample_file() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    [
        std::env::var_os("ENJOY_SAMPLES").map(PathBuf::from),
        Some(exe_dir.join("../Resources/samples")),
        Some(exe_dir.join("samples")),
        Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples")),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join("jfk.wav"))
    .find(|file| file.is_file())
}

/// `checkAlign`: align the JFK sample with its transcript.
fn check_align(options: &Value) -> Value {
    let result = (|| {
        let options = if truthy(options) {
            options.clone()
        } else {
            json!({ "language": "en" })
        };
        let sample = sample_file().ok_or("Audio file was not found: samples/jfk.wav")?;
        let sample = sample.to_string_lossy().into_owned();
        align(&Value::String(sample), &json!(CHECK_TRANSCRIPT), &options)
    })();
    match result {
        Ok(_) => json!({ "success": true, "log": "" }),
        Err(error) => json!({ "success": false, "log": error }),
    }
}

#[cfg(test)]
#[path = "echogarden_tests.rs"]
mod tests;
