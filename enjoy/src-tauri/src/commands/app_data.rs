//! `app` namespace: disk usage and free space, the user-settings reset, the network
//! diagnostics, and the folder part of `app-reset` (`src/main/window.ts`).

use crate::backend::Backend;
use crate::commands::user_settings;
use crate::ipc::{IpcResult, json};
use crate::network_policy;
use serde_json::{Value, json as value};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub async fn handle(backend: &Backend, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "app-disk-usage" => disk_usage(backend),
        "app-disk-free" => json(disk_free(backend)),
        "app-network-policy-diagnostics" => Ok(network_policy::diagnostics()),
        "app-reset-settings" => match backend.connected().await {
            Ok(connected) => user_settings::delete(&connected, None).await.and_then(json),
            Err(error) => Err(error),
        },
        _ => return None,
    })
}

/// The files `app-reset` deletes: the current profile folder and `settings.json`.
/// The library's other profiles stay.
pub fn reset_files(backend: &Backend) -> Result<(), String> {
    let user_data = backend
        .user_data_path()?
        .ok_or("The user data path is not ready.")?;
    let ignore_missing = |result: std::io::Result<()>| match result {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    };
    ignore_missing(fs::remove_dir_all(user_data))?;
    ignore_missing(fs::remove_file(backend.settings.file()))
}

/// `fs.statSync` size walk: files count their length, folders the sum of their entries,
/// anything unreadable counts 0.
fn size_of(path: &Path) -> u64 {
    let Ok(metadata) = fs::metadata(path) else {
        return 0;
    };
    if metadata.is_file() {
        metadata.len()
    } else if metadata.is_dir() {
        fs::read_dir(path).map_or(0, |entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| size_of(&entry.path()))
                .sum()
        })
    } else {
        0
    }
}

fn usage_report(entries: &[(&str, PathBuf)]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|(name, path)| {
                value!({ "name": name, "path": path.display().to_string(), "size": size_of(path) })
            })
            .collect(),
    )
}

fn disk_usage(backend: &Backend) -> IpcResult {
    let library = backend.library_path()?;
    let user_data = backend
        .user_data_path()?
        .ok_or("The user data path is not ready.")?;
    let cache = library.join("cache");
    fs::create_dir_all(&cache).map_err(|error| format!("Failed to create cache: {error}"))?;
    Ok(usage_report(&[
        ("library", library.clone()),
        ("database", backend.db_path()?.unwrap_or_default()),
        ("settings", backend.settings.file().to_path_buf()),
        ("audios", user_data.join("audios")),
        ("videos", user_data.join("videos")),
        ("segments", user_data.join("segments")),
        ("speeches", user_data.join("speeches")),
        ("recordings", user_data.join("recordings")),
        ("waveforms", library.join("waveforms")),
        ("logs", library.join("logs")),
        ("cache", cache),
    ]))
}

/// `statfsSync(library).bsize * bavail`, 0 on any error.
fn disk_free(backend: &Backend) -> u64 {
    backend
        .library_path()
        .ok()
        .and_then(|library| available_bytes(&library))
        .unwrap_or(0)
}

fn available_bytes(path: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stat` is only read after statfs reports success.
    let stat = unsafe {
        if libc::statfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    Some(stat.f_bsize as u64 * stat.f_bavail as u64)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;
    use serde_json::json;

    fn backend(dir: &Path) -> Backend {
        let backend = Backend::new(
            SettingsStore::new(&dir.join("userData")),
            dir.join("Documents"),
            Box::new(|_, _| {}),
        );
        backend
            .settings
            .set("user", json!({"id": "local"}))
            .unwrap();
        backend
    }

    #[test]
    fn sizes_sum_nested_files_and_count_missing_paths_as_zero() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/one"), [0u8; 10]).unwrap();
        fs::write(dir.path().join("a/b/two"), [0u8; 5]).unwrap();
        assert_eq!(size_of(&dir.path().join("a")), 15);
        assert_eq!(size_of(&dir.path().join("a/one")), 10);
        assert_eq!(size_of(&dir.path().join("missing")), 0);
        let report = usage_report(&[("a", dir.path().join("a")), ("gone", dir.path().join("x"))]);
        assert_eq!(report[0]["name"], "a");
        assert_eq!(report[0]["size"], 15);
        assert_eq!(report[1]["size"], 0);
    }

    #[test]
    fn usage_lists_the_eleven_locations_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        let library = backend.library_path().unwrap();
        fs::create_dir_all(library.join("local/audios")).unwrap();
        fs::write(library.join("local/audios/a.mp3"), [0u8; 7]).unwrap();
        let report = disk_usage(&backend).unwrap();
        let names: Vec<&str> = report
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "library",
                "database",
                "settings",
                "audios",
                "videos",
                "segments",
                "speeches",
                "recordings",
                "waveforms",
                "logs",
                "cache"
            ]
        );
        assert_eq!(report[3]["size"], 7);
        assert_eq!(report[0]["size"], 7);
        assert!(library.join("cache").is_dir());
    }

    #[test]
    fn free_space_is_positive_for_a_real_folder_and_none_for_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        assert!(available_bytes(dir.path()).unwrap() > 0);
        assert_eq!(available_bytes(&dir.path().join("missing")), None);
        assert!(disk_free(&backend(dir.path())) > 0);
    }

    #[test]
    fn reset_deletes_the_profile_folder_and_settings_only() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        let library = backend.library_path().unwrap();
        fs::create_dir_all(library.join("local/audios")).unwrap();
        fs::write(library.join("local/audios/a.mp3"), b"x").unwrap();
        fs::create_dir_all(library.join("other")).unwrap();
        fs::write(library.join("other/keep"), b"x").unwrap();
        assert!(backend.settings.file().exists());

        reset_files(&backend).unwrap();
        assert!(!library.join("local").exists());
        assert!(!backend.settings.file().exists());
        assert!(library.join("other/keep").exists());
        // With the settings gone there is no profile to reset.
        assert_eq!(
            reset_files(&backend).unwrap_err(),
            "The user data path is not ready."
        );
    }
}
