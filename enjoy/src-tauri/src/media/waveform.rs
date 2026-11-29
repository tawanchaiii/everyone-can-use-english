//! `src/main/waveform.ts`: peaks cached as `<library>/waveforms/<id>.waveform.json`,
//! and the data the renderer draws, built with audiowaveform and the pitch contour (ADR-024).

use super::{audiowaveform, pitch};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn file(library: &Path, id: &str) -> Result<PathBuf, String> {
    // The id is an md5 from the renderer; a separator would escape the folder.
    if id.is_empty() || id.contains(['/', '\\', '\0']) || id == ".." {
        return Err(format!("Invalid waveform id: {id:?}"));
    }
    let dir = library.join("waveforms");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir.join(format!("{id}.waveform.json")))
}

/// Samples per window at 8 kHz: 500 windows a second, finer than a 3 px bar at the 4x zoom (200 bars a second).
const SAMPLES_PER_PIXEL: u32 = 16;

/// What `audiowaveform-generate` returns and the renderer saves. `peaks` is every window's
/// minimum then maximum as 16-bit integers; `frequencies` is `extractFrequencies`.
/// The old format has no `version`, 8 kHz float samples in `peaks`, and no `samplesPerPixel`.
pub fn generate(samples: &[i16]) -> Value {
    let waveform = audiowaveform::generate(samples, pitch::SAMPLE_RATE, SAMPLES_PER_PIXEL);
    let peaks: Vec<i16> = waveform
        .windows
        .iter()
        .flat_map(|&(min, max)| [min, max])
        .collect();
    json!({
        "version": 2,
        "sampleRate": pitch::SAMPLE_RATE,
        "samplesPerPixel": SAMPLES_PER_PIXEL,
        "duration": samples.len() as f64 / f64::from(pitch::SAMPLE_RATE),
        "peaks": peaks,
        "frequencies": pitch::extract_frequencies(samples),
    })
}

/// `Waveform.find`: the saved data, or `null`.
pub fn find(library: &Path, id: &str) -> Result<Value, String> {
    match fs::read(file(library, id)?) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error.to_string()),
    }
}

/// `Waveform.save`: `fs.writeJsonSync`, compact JSON.
pub fn save(library: &Path, id: &str, data: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(data).map_err(|error| error.to_string())?;
    fs::write(file(library, id)?, bytes).map_err(|error| error.to_string())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn generates_the_data_the_renderer_draws() {
        let samples: Vec<i16> = (0..40).map(|i| if i < 20 { i } else { -i }).collect();
        let data = generate(&samples);
        assert_eq!(data["version"], 2);
        assert_eq!(data["sampleRate"], 8000);
        assert_eq!(data["samplesPerPixel"], 16);
        assert_eq!(data["duration"], 0.005);
        // Windows of 16, 16 and 8 samples: min then max of each.
        assert_eq!(data["peaks"], json!([0, 15, -31, 19, -39, -32]));
        assert_eq!(data["frequencies"], json!([]));
    }

    #[test]
    fn saves_and_finds_like_waveform_ts() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find(dir.path(), "abc").unwrap(), Value::Null);
        let data = json!({"sampleRate": 16000, "peaks": [0.5, -0.25, 1], "duration": 1.5});
        save(dir.path(), "abc", &data).unwrap();
        assert_eq!(find(dir.path(), "abc").unwrap(), data);
        let text = fs::read_to_string(dir.path().join("waveforms/abc.waveform.json")).unwrap();
        assert_eq!(
            text,
            r#"{"sampleRate":16000,"peaks":[0.5,-0.25,1],"duration":1.5}"#
        );
        assert!(save(dir.path(), "../evil", &data).is_err());
    }
}
