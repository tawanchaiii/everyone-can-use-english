//! `src/main/ffmpeg.ts`: the fluent-ffmpeg wrapper, as plain `ffmpeg` and `ffprobe` calls.
//! Every method builds the same argv fluent-ffmpeg spawns (`scripts/ffmpeg-args-record.mjs`
//! records it; the tests below compare). Methods block; async callers use `spawn_blocking`.
//!
//! `prepareForWhisper` is not ported: whisper.cpp is dropped (ADR-004) and nothing else calls it.

use super::{binaries, paths::MediaPaths, wav::Pcm};
use serde_json::{Map, Number, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `FFMPEG_CONVERT_WAV_OPTIONS` (`src/constants`).
const CONVERT_WAV_OPTIONS: [&str; 6] = ["-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"];
/// `h264_videotoolbox -q:v`, picked by measurement against libx264 `-crf 30 -preset
/// superfast` (ADR-025).
const VIDEOTOOLBOX_QUALITY: u32 = 45;
const LOCAL_PROTOCOLS: [&str; 2] = ["-protocol_whitelist", "file,pipe"];

pub struct Ffmpeg {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    paths: MediaPaths,
}

impl Ffmpeg {
    pub fn new(paths: MediaPaths) -> Result<Self, String> {
        Ok(Self::with_binaries(
            binaries::ffmpeg()?,
            binaries::ffprobe()?,
            paths,
        ))
    }

    pub fn with_binaries(ffmpeg: PathBuf, ffprobe: PathBuf, paths: MediaPaths) -> Self {
        Self {
            ffmpeg,
            ffprobe,
            paths,
        }
    }

    /// `checkCommand`: ffmpeg runs and lists its formats.
    pub fn check_command(&self) -> bool {
        self.run_ffmpeg(&["-formats".into()]).is_ok()
    }

    /// `generateMetadata`: the object fluent-ffmpeg's `ffprobe` yields, stored as-is in the database.
    pub fn generate_metadata(&self, input: &str) -> Result<Value, String> {
        self.probe(&self.paths.local_media_path(input)?, true)
    }

    /// `generateCover`: one 640 px wide frame from the middle of the input.
    pub fn generate_cover(&self, input: &str, output: &str) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = self.paths.local_media_path(output)?;
        let mark = cover_timemark(&self.probe(&input, false)?)?;
        make_parent(&output)?;
        let mark = mark.to_string();
        let mut args: Vec<String> = LOCAL_PROTOCOLS.map(String::from).to_vec();
        args.extend(["-ss", &mark, "-i", &input, "-y", "-filter_complex"].map(String::from));
        args.extend(
            [
                "scale=w=640:h=trunc(ow/a/2)*2[size0];[size0]split=1[screen0]",
                "-vframes",
                "1",
                "-map",
                "[screen0]",
                &output,
            ]
            .map(String::from),
        );
        self.run_ffmpeg(&args)?;
        Ok(output)
    }

    pub fn ensure_sample_rate(
        &self,
        input: &str,
        output: &str,
        sample_rate: u32,
    ) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = self.paths.local_media_path(output)?;
        remove_file_if_exists(&output)?;
        self.run_ffmpeg(&convert_argv(
            &input,
            &["-ar", &sample_rate.to_string()],
            &output,
        ))?;
        Ok(output)
    }

    pub fn convert_to_wav(
        &self,
        input: &str,
        output: &str,
        extra: &[String],
    ) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = self.paths.local_media_path(output)?;
        let mut options: Vec<&str> = CONVERT_WAV_OPTIONS.to_vec();
        options.extend(extra.iter().map(String::as_str));
        make_parent(&output)?;
        self.run_ffmpeg(&convert_argv(&input, &options, &output))?;
        require_output(&output)
    }

    /// `transcode`: WAV by default, into the cache folder when no output is given.
    /// Resolves to the output as an `enjoy://` URL.
    pub fn transcode(
        &self,
        input: &str,
        output: Option<&str>,
        options: Option<&[String]>,
    ) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = match output {
            Some(output) => output.to_string(),
            None => {
                let name = Path::new(&input).file_name().map(|n| n.to_string_lossy());
                let name = name.as_deref().unwrap_or_default();
                self.paths
                    .cache()?
                    .join(format!("{name}.wav"))
                    .to_string_lossy()
                    .into_owned()
            }
        };
        let output = self.paths.local_media_path(&output)?;
        let default: Vec<String> = CONVERT_WAV_OPTIONS.map(String::from).to_vec();
        let options: Vec<&str> = options
            .unwrap_or(&default)
            .iter()
            .map(String::as_str)
            .collect();
        make_parent(&output)?;
        self.run_ffmpeg(&convert_argv(&input, &options, &output))?;
        require_output(&output)?;
        Ok(self.paths.path_to_enjoy_url(&output))
    }

    /// `crop`: the span from `start` to `end` seconds, in the output's format.
    pub fn crop(&self, input: &str, start: f64, end: f64, output: &str) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = self.paths.local_media_path(output)?;
        make_parent(&output)?;
        let (start, end) = (start.to_string(), end.to_string());
        self.run_ffmpeg(&convert_argv(
            &input,
            &["-ss", &start, "-to", &end],
            &output,
        ))?;
        Ok(output)
    }

    /// `concat`: join the inputs with ffmpeg's concat filter. Which streams it joins
    /// follows the first input, as fluent-ffmpeg's `mergeToFile` probes it.
    pub fn concat(&self, inputs: &[String], output: &str) -> Result<String, String> {
        let inputs = inputs
            .iter()
            .map(|input| self.paths.local_media_path(input))
            .collect::<Result<Vec<_>, _>>()?;
        let output = self.paths.local_media_path(output)?;
        make_parent(&output)?;
        self.paths.cache()?;
        let first = inputs.first().ok_or("Invalid input index")?;
        let metadata = self.probe(first, false)?;
        let has = |kind: &str| streams(&metadata).any(|s| s["codec_type"] == kind) as u8;
        let filter = format!(
            "concat=n={}:v={}:a={}",
            inputs.len(),
            has("video"),
            has("audio")
        );
        let input_refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        let mut args = input_args(&input_refs);
        args.extend(["-y", "-filter_complex", &filter, &output].map(String::from));
        self.run_ffmpeg(&args)?;
        Ok(output)
    }

    /// H.264 from the Apple hardware encoder (ADR-025). `-q:v` is its constant-quality
    /// scale, 1 to 100, higher is better; libx264's `-crf` and `-preset` do nothing there.
    pub fn compress_video(&self, input: &str, output: &str) -> Result<String, String> {
        let quality = VIDEOTOOLBOX_QUALITY.to_string();
        let options = [
            "-c:v",
            "h264_videotoolbox",
            "-q:v",
            &quality,
            "-tag:v",
            "avc1",
            "-movflags",
            "faststart",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ];
        // No libx264 to fall back on: a session the hardware refuses (a frame too big, say) ends
        // the import with this message, in under a second.
        self.convert_to(input, output, &options).map_err(|error| {
            format!("The hardware H.264 encoder (h264_videotoolbox) failed: {error}")
        })
    }

    /// No `-preset` (the old argv had one for libx264): the build has no encoder with that
    /// option, so ffmpeg refuses it, and the mp3 encoder never read it (ADR-025).
    pub fn compress_audio(&self, input: &str, output: &str) -> Result<String, String> {
        self.convert_to(
            input,
            output,
            &["-ar", "16000", "-b:a", "32000", "-ac", "1"],
        )
    }

    fn convert_to(&self, input: &str, output: &str, options: &[&str]) -> Result<String, String> {
        let input = self.paths.local_media_path(input)?;
        let output = self.paths.local_media_path(output)?;
        make_parent(&output)?;
        self.run_ffmpeg(&convert_argv(&input, options, &output))?;
        Ok(output)
    }

    /// Channel 0 of the first audio stream as signed 16-bit PCM at `rate`, read from ffmpeg's
    /// stdout (`getChannelData(0)` of `decodeAudioData`, which WebKit cuts short, ADR-024).
    pub fn decode_pcm(&self, input: &str, rate: u32) -> Result<Pcm, String> {
        let input = self.paths.local_media_path(input)?;
        let mut args = input_args(&[&input]);
        args.extend(
            [
                "-vn",
                "-af",
                "pan=mono|c0=c0",
                "-ar",
                &rate.to_string(),
                "-f",
                "s16le",
                "-",
            ]
            .map(String::from),
        );
        let bytes = self.run_ffmpeg_stdout(&args)?;
        let samples = bytes
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(Pcm { samples, rate })
    }

    fn run_ffmpeg(&self, args: &[String]) -> Result<(), String> {
        self.run_ffmpeg_stdout(args).map(|_| ())
    }

    fn run_ffmpeg_stdout(&self, args: &[String]) -> Result<Vec<u8>, String> {
        let output = Command::new(&self.ffmpeg)
            .args(args)
            .output()
            .map_err(|error| format!("Cannot run ffmpeg: {error}"))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
        Err(format!(
            "ffmpeg exited with code {}: {}",
            exit_code(&output.status),
            last.unwrap_or_default()
        ))
    }

    /// `ffprobe -show_streams -show_format [-protocol_whitelist file,pipe] <input>`, parsed as
    /// fluent-ffmpeg does. Only `generateMetadata` passes the whitelist; the probes inside
    /// `thumbnail` and `mergeToFile` do not, and the argv equality tests pin that.
    fn probe(&self, input: &str, whitelist: bool) -> Result<Value, String> {
        let output = Command::new(&self.ffprobe)
            .args(["-show_streams", "-show_format"])
            .args(if whitelist { &LOCAL_PROTOCOLS[..] } else { &[] })
            .arg(input)
            .output()
            .map_err(|error| format!("Cannot run ffprobe: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "ffprobe exited with code {}\n{stderr}",
                exit_code(&output.status)
            ));
        }
        Ok(parse_ffprobe_output(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

fn exit_code(status: &std::process::ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "signal".into(), |code| code.to_string())
}

/// Each input behind the local-only protocol whitelist.
fn input_args(inputs: &[&str]) -> Vec<String> {
    inputs
        .iter()
        .flat_map(|input| [LOCAL_PROTOCOLS[0], LOCAL_PROTOCOLS[1], "-i", input])
        .map(String::from)
        .collect()
}

fn convert_argv(input: &str, options: &[&str], output: &str) -> Vec<String> {
    let mut args = input_args(&[input]);
    args.push("-y".into());
    args.extend(options.iter().map(|option| (*option).to_string()));
    args.push(output.into());
    args
}

fn make_parent(output: &str) -> Result<(), String> {
    match Path::new(output).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => {
            fs::create_dir_all(dir).map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

fn remove_file_if_exists(path: &str) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

fn require_output(output: &str) -> Result<String, String> {
    if Path::new(output).exists() {
        Ok(output.to_string())
    } else {
        Err("FFmpeg command failed".into())
    }
}

fn streams(metadata: &Value) -> impl Iterator<Item = &Value> {
    metadata["streams"].as_array().into_iter().flatten()
}

/// JavaScript `Number(value)` for the shapes `parse_ffprobe_output` yields.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The `-ss` of a cover: half way through the largest video stream
/// (`screenshots` in fluent-ffmpeg: duration from the stream, else the format).
fn cover_timemark(metadata: &Value) -> Result<f64, String> {
    let mut biggest = (0.0_f64, None);
    for stream in streams(metadata).filter(|s| s["codec_type"] == "video") {
        let area = js_number(&stream["width"]).unwrap_or(f64::NAN)
            * js_number(&stream["height"]).unwrap_or(f64::NAN);
        if area > biggest.0 {
            biggest = (area, Some(stream));
        }
    }
    let Some(stream) = biggest.1 else {
        return Err("No video stream in input, cannot take screenshots".into());
    };
    let duration = js_number(&stream["duration"])
        .or_else(|| js_number(&metadata["format"]["duration"]))
        .ok_or("Could not get input duration, please specify fixed timemarks")?;
    Ok(duration * 50.0 / 100.0)
}

/// fluent-ffmpeg's `parseFfprobeOutput` plus its `TAG:` and `DISPOSITION:` regrouping.
/// Whole decimals become integers, as `JSON.stringify` of a JS number writes them.
pub fn parse_ffprobe_output(out: &str) -> Value {
    let mut lines = out
        .split(['\r', '\n'])
        .filter(|line| !line.is_empty())
        .peekable();
    let (mut streams, mut chapters, mut format) = (Vec::new(), Vec::new(), Map::new());
    while let Some(line) = lines.next() {
        let lower = line.to_lowercase();
        if lower.starts_with("[stream") {
            streams.push(Value::Object(parse_block(&mut lines, "stream")));
        } else if lower.starts_with("[chapter") {
            chapters.push(Value::Object(parse_block(&mut lines, "chapter")));
        } else if lower == "[format]" {
            format = parse_block(&mut lines, "format");
        }
    }
    let mut format = Value::Object(format);
    regroup(&mut format);
    streams.iter_mut().for_each(regroup);
    let mut data = Map::new();
    data.insert("streams".into(), Value::Array(streams));
    data.insert("format".into(), format);
    data.insert("chapters".into(), Value::Array(chapters));
    Value::Object(data)
}

fn parse_block<'a>(lines: &mut impl Iterator<Item = &'a str>, name: &str) -> Map<String, Value> {
    let mut block = Map::new();
    let closing = format!("[/{name}]");
    for line in lines {
        if line.to_lowercase() == closing {
            break;
        }
        if line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) else {
            continue;
        };
        block.insert(key.to_string(), parse_value(key, value));
    }
    block
}

fn parse_value(key: &str, value: &str) -> Value {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if key.starts_with("TAG:") || !digits(whole) || !digits(fraction) {
        return Value::String(value.to_string());
    }
    match value.parse::<f64>() {
        Ok(number) if number.fract() == 0.0 && number.abs() < 9e15 => {
            Value::Number((number as i64).into())
        }
        Ok(number) => {
            Number::from_f64(number).map_or_else(|| Value::String(value.into()), Value::Number)
        }
        Err(_) => Value::String(value.to_string()),
    }
}

fn regroup(target: &mut Value) {
    let Some(map) = target.as_object_mut() else {
        return;
    };
    for (prefix, group) in [("TAG:", "tags"), ("DISPOSITION:", "disposition")] {
        let keys: Vec<String> = map
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        if keys.is_empty() {
            continue;
        }
        let mut grouped = match map.remove(group) {
            Some(Value::Object(existing)) => existing,
            _ => Map::new(),
        };
        for key in keys {
            if let Some(value) = map.remove(&key) {
                grouped.insert(key[prefix.len()..].to_string(), value);
            }
        }
        map.insert(group.into(), Value::Object(grouped));
    }
}

#[cfg(test)]
#[path = "ffmpeg_tests.rs"]
mod tests;
