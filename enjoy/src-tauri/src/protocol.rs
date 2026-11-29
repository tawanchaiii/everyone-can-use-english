//! The `enjoy://` protocol (`src/main.ts` handler and `src/main/library-file-response.ts`):
//! library media with single byte ranges, HEAD, 404 and 416.
//!
//! wry hands WebKit the whole body at once (`research/tauri-electron-apis.md` section 1),
//! so an open-ended or oversized range is answered with at most `MAX_SLICE` bytes, which
//! HTTP allows; WebKit then asks for the next slice. A request without a Range header still
//! gets the whole file, as `fetch()` callers decode it in one piece.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tauri::http::{Response, StatusCode, header};

const MAX_SLICE: u64 = 4 * 1024 * 1024;
const LIBRARY_PROFILE_FOLDERS: [&str; 6] = [
    "audios",
    "videos",
    "recordings",
    "speeches",
    "segments",
    "documents",
];

#[derive(Debug, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
}

/// Where an `enjoy://` URL points. WebKit passes the URL as the page wrote it
/// (`enjoy://library/...`); Tauri-generated URLs use `enjoy://localhost/...`.
pub fn is_learning_asset(uri: &str) -> bool {
    let rest = uri.strip_prefix("enjoy://").unwrap_or_default();
    rest.strip_prefix("localhost/")
        .unwrap_or(rest)
        .starts_with("library/learning-assets/")
}

/// The learning runtime answers its own assets (`commands::learning::serve_asset`); this is
/// Electron's answer when `db.learning` is not open.
pub fn learning_asset_unavailable() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("Cache-Control", "no-store")
        .body(b"Learning asset unavailable".to_vec())
        .unwrap_or_default()
}

pub fn resolve_path(uri: &str, user_data: Option<&Path>, library: &Path) -> Option<PathBuf> {
    let rest = uri.strip_prefix("enjoy://")?;
    let rest = rest.strip_prefix("localhost/").unwrap_or(rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let relative = rest.strip_prefix("library/")?;
    let first = relative.split('/').next().unwrap_or_default();
    if LIBRARY_PROFILE_FOLDERS.contains(&first) {
        Some(user_data?.join(relative))
    } else {
        Some(library.join(relative))
    }
}

/// `parseRange`: one `bytes=a-b`, `bytes=a-` or `bytes=-n` range; `Err` means 416.
fn parse_range(value: Option<&str>, size: u64) -> Result<Option<ByteRange>, ()> {
    let Some(value) = value else { return Ok(None) };
    let spec = value
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes="))
        .map(|_| &value[6..])
        .ok_or(())?;
    let (start, end) = spec.split_once('-').ok_or(())?;
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if !digits(start) || !digits(end) || (start.is_empty() && end.is_empty()) || size == 0 {
        return Err(());
    }
    if start.is_empty() {
        let suffix: u64 = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        return Ok(Some(ByteRange {
            start: size.saturating_sub(suffix),
            end: size - 1,
        }));
    }
    let start: u64 = start.parse().map_err(|_| ())?;
    if start >= size {
        return Err(());
    }
    let requested_end = if end.is_empty() {
        size - 1
    } else {
        end.parse().map_err(|_| ())?
    };
    if requested_end < start {
        return Err(());
    }
    Ok(Some(ByteRange {
        start,
        end: requested_end.min(size - 1),
    }))
}

fn empty(status: StatusCode, headers: &[(&str, String)]) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_LENGTH, "0");
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    builder.body(Vec::new()).unwrap_or_default()
}

/// `serveLibraryFile` for one request.
pub fn serve(path: &Path, method: &str, range: Option<&str>) -> Response<Vec<u8>> {
    let method = method.to_ascii_uppercase();
    if method != "GET" && method != "HEAD" {
        return empty(
            StatusCode::METHOD_NOT_ALLOWED,
            &[("Allow", "GET, HEAD".into())],
        );
    }
    let Ok(mut file) = File::open(path) else {
        return empty(StatusCode::NOT_FOUND, &[]);
    };
    let size = match file.metadata() {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return empty(StatusCode::NOT_FOUND, &[]),
    };
    let Ok(range) = parse_range(range, size) else {
        return empty(
            StatusCode::RANGE_NOT_SATISFIABLE,
            &[
                ("Accept-Ranges", "bytes".into()),
                ("Content-Range", format!("bytes */{size}")),
            ],
        );
    };
    let range = range.map(|range| ByteRange {
        start: range.start,
        end: range.end.min(range.start + MAX_SLICE - 1),
    });
    let selected = range
        .as_ref()
        .map(|r| (r.start, r.end))
        .or((size > 0).then(|| (0, size - 1)));
    let length = selected.map_or(0, |(start, end)| end - start + 1);
    let mime = mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream");
    let mut builder = Response::builder()
        .status(if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header("Accept-Ranges", "bytes")
        .header(header::CONTENT_LENGTH, length.to_string())
        .header(header::CONTENT_TYPE, mime)
        // The privileged scheme was CORS-enabled in Electron; the renderer origin differs under Tauri.
        .header("Access-Control-Allow-Origin", "*")
        .header(
            "Access-Control-Expose-Headers",
            "Content-Range, Content-Length, Accept-Ranges",
        );
    if let Some(range) = &range {
        builder = builder.header(
            "Content-Range",
            format!("bytes {}-{}/{size}", range.start, range.end),
        );
    }
    let body = match selected {
        Some((start, _)) if method == "GET" => {
            let mut body = vec![0; usize::try_from(length).unwrap_or(0)];
            if file
                .seek(SeekFrom::Start(start))
                .and_then(|_| file.read_exact(&mut body))
                .is_err()
            {
                return empty(StatusCode::INTERNAL_SERVER_ERROR, &[]);
            }
            body
        }
        _ => Vec::new(),
    };
    builder.body(body).unwrap_or_default()
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;

    #[test]
    fn maps_urls_like_the_electron_handler() {
        let (user, library) = (Path::new("/L/local"), Path::new("/L"));
        assert_eq!(
            resolve_path("enjoy://library/videos/a.mp4", Some(user), library),
            Some(PathBuf::from("/L/local/videos/a.mp4"))
        );
        assert_eq!(
            resolve_path(
                "enjoy://localhost/library/videos/a.mp4",
                Some(user),
                library
            ),
            Some(PathBuf::from("/L/local/videos/a.mp4"))
        );
        assert_eq!(
            resolve_path("enjoy://library/cache/x.mp3", Some(user), library),
            Some(PathBuf::from("/L/cache/x.mp3"))
        );
        assert_eq!(
            resolve_path("enjoy://library/videos/a.jpg?v=1", Some(user), library),
            Some(PathBuf::from("/L/local/videos/a.jpg"))
        );
        assert_eq!(
            resolve_path("enjoy://library/videos/a.mp4", None, library),
            None
        );
        assert_eq!(
            resolve_path("https://library/videos/a.mp4", Some(user), library),
            None
        );
    }

    #[test]
    fn parses_ranges_like_library_file_response() {
        assert_eq!(parse_range(None, 10), Ok(None));
        assert_eq!(
            parse_range(Some("bytes=2-5"), 10),
            Ok(Some(ByteRange { start: 2, end: 5 }))
        );
        assert_eq!(
            parse_range(Some("bytes=2-"), 10),
            Ok(Some(ByteRange { start: 2, end: 9 }))
        );
        assert_eq!(
            parse_range(Some("bytes=-3"), 10),
            Ok(Some(ByteRange { start: 7, end: 9 }))
        );
        assert_eq!(
            parse_range(Some("bytes=-30"), 10),
            Ok(Some(ByteRange { start: 0, end: 9 }))
        );
        assert_eq!(
            parse_range(Some("BYTES=0-99"), 10),
            Ok(Some(ByteRange { start: 0, end: 9 }))
        );
        for bad in [
            "bytes=10-",
            "bytes=5-2",
            "bytes=-0",
            "bytes=-",
            "items=0-1",
            "bytes=0-1,3-4",
        ] {
            assert_eq!(parse_range(Some(bad), 10), Err(()), "{bad}");
        }
        assert_eq!(parse_range(Some("bytes=0-"), 0), Err(()));
    }

    #[test]
    fn serves_whole_files_slices_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp3");
        std::fs::write(&path, b"0123456789").unwrap();
        let whole = serve(&path, "GET", None);
        assert_eq!(whole.status(), 200);
        assert_eq!(whole.body(), b"0123456789");
        assert_eq!(whole.headers()["content-type"], "audio/mpeg");
        let part = serve(&path, "GET", Some("bytes=2-4"));
        assert_eq!(part.status(), 206);
        assert_eq!(part.body(), b"234");
        assert_eq!(part.headers()["content-range"], "bytes 2-4/10");
        let head = serve(&path, "HEAD", Some("bytes=0-"));
        assert_eq!((head.status().as_u16(), head.body().len()), (206, 0));
        assert_eq!(head.headers()["content-length"], "10");
        assert_eq!(serve(&path, "GET", Some("bytes=20-")).status(), 416);
        assert_eq!(serve(&path, "POST", None).status(), 405);
        assert_eq!(
            serve(&dir.path().join("missing"), "GET", None).status(),
            404
        );
        assert_eq!(serve(dir.path(), "GET", None).status(), 404);
    }

    #[test]
    fn caps_large_slices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.mp4");
        std::fs::write(&path, vec![7u8; (MAX_SLICE + 10) as usize]).unwrap();
        let part = serve(&path, "GET", Some("bytes=0-"));
        assert_eq!(part.body().len() as u64, MAX_SLICE);
        assert_eq!(
            part.headers()["content-range"],
            format!("bytes 0-{}/{}", MAX_SLICE - 1, MAX_SLICE + 10)
        );
    }
}
