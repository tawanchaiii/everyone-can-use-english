#![expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]

use super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

const CASES: &str = "../rust/app-cases/ffmpeg";
const IPC_FIXTURES: &str = "../rust/app-cases/ipc/fixtures";

/// A temp library laid out like the recorder's run, plus fake `ffmpeg`/`ffprobe`
/// scripts that log their argv. The fake ffprobe then runs the real one.
struct Rig {
    dir: tempfile::TempDir,
    paths: MediaPaths,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let library = root.join("library");
        let user_data = library.join("local");
        fs::create_dir_all(user_data.join("audios")).unwrap();
        fs::create_dir_all(root.join("fixtures")).unwrap();
        // The recorded run had `out/` by then; ensureSampleRate does not create its output folder.
        fs::create_dir_all(root.join("out")).unwrap();
        for wav in ["one-second.wav", "two-seconds.wav"] {
            fs::copy(
                format!("{IPC_FIXTURES}/{wav}"),
                root.join("fixtures").join(wav),
            )
            .unwrap();
        }
        fs::copy(
            format!("{CASES}/fixtures/tiny.mp4"),
            root.join("fixtures/tiny.mp4"),
        )
        .unwrap();
        fs::copy(
            format!("{IPC_FIXTURES}/one-second.wav"),
            user_data.join("audios/in.wav"),
        )
        .unwrap();
        let paths = MediaPaths {
            user_data: Some(user_data),
            library,
        };
        Self { dir, paths }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn real(&self) -> Ffmpeg {
        Ffmpeg::new(self.paths.clone()).unwrap()
    }

    fn logging(&self) -> Ffmpeg {
        let root = self.root();
        let log = root.join("calls.log");
        let script = |name: &str, tail: &str| {
            let path = root.join(format!("fake-{name}"));
            let body = format!(
                "#!/bin/sh\n{{ echo @{name}; for a in \"$@\"; do printf '%s\\n' \"$a\"; done; }} >> '{}'\n{tail}\n",
                log.display()
            );
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let ffmpeg = script(
            "ffmpeg",
            "for last; do :; done\ncase \"$last\" in /*) touch \"$last\";; esac",
        );
        let real_ffprobe = binaries::ffprobe().unwrap();
        let ffprobe = script(
            "ffprobe",
            &format!("exec '{}' \"$@\"", real_ffprobe.display()),
        );
        Ffmpeg::with_binaries(ffmpeg, ffprobe, self.paths.clone())
    }

    /// The logged calls as `(binary, argv)`, `$TMP` restored.
    fn calls(&self) -> Vec<(String, Vec<String>)> {
        let text = fs::read_to_string(self.root().join("calls.log")).unwrap_or_default();
        let root = self.root().to_string_lossy().into_owned();
        let mut calls: Vec<(String, Vec<String>)> = Vec::new();
        for line in text.lines() {
            match line.strip_prefix('@') {
                Some(bin) => calls.push((bin.to_string(), Vec::new())),
                None => calls
                    .last_mut()
                    .unwrap()
                    .1
                    .push(line.replace(&root, "$TMP")),
            }
        }
        calls
    }

    fn fill(&self, value: &Value) -> Value {
        let text = value
            .to_string()
            .replace("$TMP", &self.root().to_string_lossy());
        serde_json::from_str(&text).unwrap()
    }
}

fn lines(file: &str) -> Vec<Value> {
    fs::read_to_string(format!("{CASES}/{file}"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    let list = value.as_array().into_iter().flatten();
    list.filter_map(Value::as_str).map(String::from).collect()
}

/// Run the recorded `method` with its recorded `args` through the Rust API.
fn run(ffmpeg: &Ffmpeg, method: &str, args: &Value) -> Result<Value, String> {
    let text = |i: usize| args[i].as_str().unwrap_or_default();
    match method {
        "checkCommand" => Ok(json!(ffmpeg.check_command())),
        "generateMetadata" => ffmpeg.generate_metadata(text(0)).map(|_| Value::Null),
        "generateCover" => ffmpeg.generate_cover(text(0), text(1)).map(Value::from),
        "ensureSampleRate" => {
            let rate = args.get(2).and_then(Value::as_u64).unwrap_or(16000) as u32;
            ffmpeg
                .ensure_sample_rate(text(0), text(1), rate)
                .map(Value::from)
        }
        "convertToWav" => ffmpeg
            .convert_to_wav(text(0), text(1), &strings(&args[2]))
            .map(Value::from),
        "transcode" => {
            let options = args.get(2).map(strings);
            let output = args.get(1).and_then(Value::as_str);
            ffmpeg
                .transcode(text(0), output, options.as_deref())
                .map(Value::from)
        }
        "crop" => {
            let o = &args[1];
            let (start, end) = (
                o["startTime"].as_f64().unwrap(),
                o["endTime"].as_f64().unwrap(),
            );
            ffmpeg
                .crop(text(0), start, end, o["output"].as_str().unwrap())
                .map(Value::from)
        }
        "concat" => ffmpeg.concat(&strings(&args[0]), text(1)).map(Value::from),
        "compressVideo" => ffmpeg.compress_video(text(0), text(1)).map(Value::from),
        "compressAudio" => ffmpeg.compress_audio(text(0), text(1)).map(Value::from),
        other => panic!("unknown method {other}"),
    }
}

#[test]
fn spawns_the_argv_fluent_ffmpeg_spawned() {
    let cases = lines("args.jsonl");
    assert!(cases.len() >= 15);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let rig = Rig::new();
        let out = run(
            &rig.logging(),
            case["method"].as_str().unwrap(),
            &rig.fill(&case["args"]),
        );
        // ffprobe appends its stderr, which names the machine's build; the first line is the contract.
        let got = match (&out, case.get("error").and_then(Value::as_str)) {
            (Err(message), Some(expected)) => {
                json!([message.lines().next(), expected.lines().next()])
            }
            (Ok(value), None) => json!([value, rig.fill(&case["result"])]),
            _ => json!([format!("{out:?}"), case.to_string()]),
        };
        assert_eq!(got[0], got[1], "{name}");
        // `ffmpeg -encoders` is fluent-ffmpeg probing its own capabilities; it changes nothing.
        let expected: Vec<(String, Vec<String>)> = case["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| {
                (
                    call["bin"].as_str().unwrap().to_string(),
                    strings(&call["argv"]),
                )
            })
            .filter(|(bin, argv)| !(bin == "ffmpeg" && argv == &["-encoders"]))
            .collect();
        assert_eq!(rig.calls(), expected, "{name}");
    }
}

#[test]
fn metadata_has_the_shape_and_types_fluent_ffmpeg_stored() {
    let cases = lines("metadata.jsonl");
    assert_eq!(cases.len(), 3);
    for case in cases {
        let rig = Rig::new();
        let input = rig.fill(&case["input"]);
        let metadata = rig
            .real()
            .generate_metadata(input.as_str().unwrap())
            .unwrap();
        let (mut metadata, mut recorded) = (metadata, rig.fill(&case["metadata"]));
        crate::replay::without_ffprobe_drift(&mut metadata);
        crate::replay::without_ffprobe_drift(&mut recorded);
        assert_eq!(metadata, recorded, "{}", case["name"]);
    }
}

#[test]
fn parses_ffprobe_text_like_fluent_ffmpeg() {
    let text = "[STREAM]\nindex=0\nduration=1.500000\nsample_rate=16000\nr_frame_rate=30/1\nstart_time=N/A\nid=007\nTAG:track=01\nTAG:title=a=b\nDISPOSITION:default=1\n[/STREAM]\n[FORMAT]\nsize=32044\nduration=2.000000\n[/FORMAT]\n";
    assert_eq!(
        parse_ffprobe_output(text),
        json!({
            "streams": [{"index": 0, "duration": 1.5, "sample_rate": 16000, "r_frame_rate": "30/1",
                "start_time": "N/A", "id": 7, "tags": {"track": "01", "title": "a=b"}, "disposition": {"default": 1}}],
            "format": {"size": 32044, "duration": 2},
            "chapters": []
        })
    );
}

#[test]
fn transcodes_a_real_file() {
    let rig = Rig::new();
    let ffmpeg = rig.real();
    let root = rig.root();
    let clip = root
        .join("fixtures/tiny.mp4")
        .to_string_lossy()
        .into_owned();
    let output = root
        .join("library/local/recordings/out.wav")
        .to_string_lossy()
        .into_owned();
    let url = ffmpeg.transcode(&clip, Some(&output), None).unwrap();
    assert_eq!(url, "enjoy://library/recordings/out.wav");
    let metadata = ffmpeg.generate_metadata(&url).unwrap();
    assert_eq!(metadata["streams"][0]["sample_rate"], 16000);
    assert_eq!(metadata["streams"][0]["channels"], 1);
    assert_eq!(metadata["format"]["format_name"], "wav");
    assert!(ffmpeg.check_command());
}

#[test]
fn decodes_a_real_file_to_mono_pcm_at_the_asked_rate() {
    let rig = Rig::new();
    let ffmpeg = rig.real();
    let root = rig.root();
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    let wav = ffmpeg
        .decode_pcm(&path("fixtures/two-seconds.wav"), 8000)
        .unwrap();
    assert_eq!(wav.rate, 8000);
    assert_eq!(wav.samples.len(), 16000);
    // A 1 s AAC track: priming and padding frames move the length by a few frames only.
    let clip = ffmpeg.decode_pcm(&path("fixtures/tiny.mp4"), 8000).unwrap();
    assert!(
        clip.samples.len().abs_diff(8000) < 1100,
        "{}",
        clip.samples.len()
    );
    assert!(clip.samples.iter().any(|&s| s.abs() > 1000));
    assert!(
        ffmpeg
            .decode_pcm(&path("fixtures/missing.wav"), 8000)
            .is_err()
    );
}

#[test]
fn makes_a_real_cover_and_a_real_crop() {
    let rig = Rig::new();
    let ffmpeg = rig.real();
    let root = rig.root();
    let cover = root.join("covers/tiny.png").to_string_lossy().into_owned();
    let clip = root
        .join("fixtures/tiny.mp4")
        .to_string_lossy()
        .into_owned();
    assert_eq!(ffmpeg.generate_cover(&clip, &cover).unwrap(), cover);
    assert_eq!(&fs::read(&cover).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    // The build has no image demuxer, so ffprobe cannot read a picture; the width is in the IHDR.
    assert_eq!(&fs::read(&cover).unwrap()[16..20], 640_u32.to_be_bytes());
    let wav = root
        .join("fixtures/two-seconds.wav")
        .to_string_lossy()
        .into_owned();
    let cropped = root.join("out/crop.wav").to_string_lossy().into_owned();
    ffmpeg.crop(&wav, 0.5, 1.0, &cropped).unwrap();
    let seconds = ffmpeg.generate_metadata(&cropped).unwrap()["format"]["duration"]
        .as_f64()
        .unwrap();
    assert!((seconds - 0.5).abs() < 0.01, "{seconds}");
}

#[test]
fn compresses_a_real_video_to_h264_and_aac() {
    let rig = Rig::new();
    let ffmpeg = rig.real();
    let root = rig.root();
    let clip = root
        .join("fixtures/tiny.mp4")
        .to_string_lossy()
        .into_owned();
    let output = root
        .join("out/compressed.mp4")
        .to_string_lossy()
        .into_owned();
    ffmpeg.compress_video(&clip, &output).unwrap();
    let metadata = ffmpeg.generate_metadata(&output).unwrap();
    let codecs: Vec<&str> = metadata["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stream| stream["codec_name"].as_str().unwrap())
        .collect();
    assert_eq!(codecs, ["h264", "aac"]);
    assert_eq!(metadata["streams"][0]["codec_tag_string"], "avc1");
}

/// The yt-dlp crate (ADR-020) merges a download as `-i audio -i video -i metadata.txt -map 0:a
/// -map 1:v -map_metadata 2 -map_chapters 2 -c:v copy -c:a copy`, so the bundled build must
/// read that FFMETADATA1 file (ADR-025); without the demuxer every YouTube import failed.
#[test]
fn merges_a_download_the_way_the_yt_dlp_crate_does() {
    let rig = Rig::new();
    let root = rig.root();
    let clip = root.join("fixtures/tiny.mp4");
    let meta = root.join("metadata.txt");
    fs::write(
        &meta,
        ";FFMETADATA1\ntitle=Enjoy\n\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=One\n",
    )
    .unwrap();
    let output = root.join("out/video.mp4");
    let run = Command::new(binaries::ffmpeg().unwrap())
        .args(["-y", "-i"])
        .arg(&clip)
        .arg("-i")
        .arg(&clip)
        .arg("-i")
        .arg(&meta)
        .args(["-map", "0:a", "-map", "1:v", "-map_metadata", "2"])
        .args(["-map_chapters", "2", "-c:v", "copy", "-c:a", "copy"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let metadata = rig
        .real()
        .generate_metadata(&output.to_string_lossy())
        .unwrap();
    assert_eq!(metadata["format"]["tags"]["title"], "Enjoy");
}
