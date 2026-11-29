//! `src/main/waveform.ts`: peaks cached as `<library>/waveforms/<id>.waveform.json`.

use serde_json::Value;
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
