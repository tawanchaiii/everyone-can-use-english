//! `view` namespace (`src/main/window.ts`) and the `youtube-provider`, `ted-provider` and
//! `audible-provider` namespaces (`src/main/providers/*`): web pages loaded in webviews.
//!
//! `view-load` is one child webview of the main window at the bounds the renderer gives
//! (ADR-016). Scraping (`view-scrape` and every provider) loads the page in a hidden
//! top-level window, reads `document.documentElement.innerHTML` once the page finished
//! loading, and closes the window. Tauri reports no load failures, so a page that has not
//! finished within the timeout counts as failed. Neither kind of window is in a
//! capability, so the pages cannot call the IPC bridge.

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use crate::network_policy::assert_allowed_network_url;
use crate::providers::{audible, ted, youtube};
use serde_json::{Value, json as value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::webview::{PageLoadEvent, WebviewBuilder};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Position, Rect, Size, Url, WebviewUrl,
    WebviewWindowBuilder,
};
use tokio::sync::oneshot;

const VIEW_LABEL: &str = "enjoy-view";
/// `view-scrape`'s own limit, also used for every provider page.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const EVAL_TIMEOUT: Duration = Duration::from_secs(10);
const INNER_HTML: &str = "document.documentElement.innerHTML";
/// `downloadTalk` presses the page's share button before reading the links.
const CLICK_SEND: &str = "document.querySelector('.icon-send')?.closest('button')?.click();";

pub async fn handle(app: &AppHandle, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    Some(match channel {
        "view-load" => view_load(app, arg(0), arg(1), arg(2)).and_then(json),
        "view-resize" => with_view(app, |view, window| {
            let (position, size) = bounds(arg(0), window);
            view.set_bounds(rect(position, size))
        }),
        "view-hide" => with_view(app, |view, _| view.hide()),
        "view-show" => with_view(app, |view, window| {
            view.show()?;
            if arg(0).is_object() {
                let (position, size) = bounds(arg(0), window);
                view.set_bounds(rect(position, size))?;
            }
            Ok(())
        }),
        "view-remove" => with_view(app, |view, _| view.close()),
        "view-scrape" => view_scrape(app, arg(0)),
        "youtube-provider-videos" => youtube_videos(app, arg(0)).await,
        "ted-provider-talks" => Ok(ted::extract_talks(
            &page_or_empty(app, ted::TALKS_URL).await,
        )),
        "ted-provider-ideas" => ted_ideas(app).await,
        "ted-provider-download-talk" => ted_download_talk(app, arg(0)).await,
        "audible-provider-categories" => audible_categories(app).await,
        "audible-provider-bestsellers" => audible_bestsellers(app, arg(0)).await,
        _ => return None,
    })
}

fn emit(events: &crate::backend::SharedEventSink, payload: Value) {
    events("view-on-state", vec![payload]);
}

fn rect(position: LogicalPosition<f64>, size: LogicalSize<f64>) -> Rect {
    Rect {
        position: Position::Logical(position),
        size: Size::Logical(size),
    }
}

/// The renderer's bounds, rounded as Electron's code rounds them. A missing field is the
/// window's origin or full size.
fn bounds(value: &Value, window: &tauri::Window) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let full = window
        .inner_size()
        .ok()
        .map(|size| size.to_logical::<f64>(window.scale_factor().unwrap_or(1.0)));
    let number = |key: &str, default: f64| {
        value
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(default)
            .round()
    };
    (
        LogicalPosition::new(number("x", 0.0), number("y", 0.0)),
        LogicalSize::new(
            number("width", full.map_or(0.0, |size| size.width)),
            number("height", full.map_or(0.0, |size| size.height)),
        ),
    )
}

/// Run `action` on the one view; no view is not an error, as in Electron.
fn with_view(
    app: &AppHandle,
    action: impl FnOnce(&tauri::Webview, &tauri::Window) -> tauri::Result<()>,
) -> IpcResult {
    if let Some(view) = app.get_webview(VIEW_LABEL) {
        let window = view.window();
        action(&view, &window).map_err(|error| error.to_string())?;
    }
    json(())
}

/// `view-load`: the embedded browser. Another call replaces the view.
fn view_load(
    app: &AppHandle,
    url: &Value,
    bounds_arg: &Value,
    options: &Value,
) -> Result<(), String> {
    let url = assert_allowed_network_url(url.as_str().unwrap_or_default(), "webview", "load")?;
    let navigatable = options
        .get("navigatable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let window = app.get_window("main").ok_or("main window not found")?;
    if let Some(old) = app.get_webview(VIEW_LABEL) {
        let _ = old.close();
    }
    let events = app.state::<Backend>().events.clone();
    // The first page and its redirects load freely; afterwards `will-navigate` is
    // refused unless the renderer asked for a navigatable view.
    let loaded = Arc::new(AtomicBool::new(false));
    let builder = WebviewBuilder::new(VIEW_LABEL, WebviewUrl::External(url.clone()))
        .on_navigation({
            let (events, loaded) = (events.clone(), loaded.clone());
            move |target| {
                if !navigation_allowed(target) {
                    return false;
                }
                let settled = loaded.load(Ordering::SeqCst);
                let state = if settled {
                    "will-navigate"
                } else {
                    "will-redirect"
                };
                emit(&events, value!({ "state": state, "url": target.as_str() }));
                navigatable || !settled
            }
        })
        .on_page_load({
            let (events, loaded) = (events.clone(), loaded.clone());
            move |view, payload| match payload.event() {
                PageLoadEvent::Started => emit(
                    &events,
                    value!({ "state": "did-navigate", "url": payload.url().as_str() }),
                ),
                PageLoadEvent::Finished => {
                    loaded.store(true, Ordering::SeqCst);
                    let events = events.clone();
                    let _ = view.eval_with_callback(INNER_HTML, move |html| {
                        let html = serde_json::from_str::<Value>(&html).unwrap_or(Value::Null);
                        emit(
                            &events,
                            value!({ "state": "did-finish-load", "html": html }),
                        );
                    });
                }
            }
        });
    let (position, size) = bounds(bounds_arg, &window);
    window
        .add_child(builder, position, size)
        .map_err(|error| error.to_string())?;
    // No `did-fail-load` reaches Rust: a page that never finishes fails after the timeout.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(LOAD_TIMEOUT).await;
        if !loaded.load(Ordering::SeqCst)
            && let Some(view) = app.get_webview(VIEW_LABEL)
        {
            emit(
                &events,
                value!({ "state": "did-fail-load", "error": "Request timed out", "url": url.as_str() }),
            );
            let _ = view.close();
        }
    });
    Ok(())
}

/// Top-level navigations a scraped or embedded page may make: web pages not on the retired hosts.
fn navigation_allowed(url: &Url) -> bool {
    url.scheme() == "about"
        || (matches!(url.scheme(), "http" | "https")
            && assert_allowed_network_url(url.as_str(), "webview", "navigate").is_ok())
}

/// `view-scrape`: answers at once; the page arrives as a `view-on-state` event.
fn view_scrape(app: &AppHandle, url: &Value) -> IpcResult {
    let url = url.as_str().unwrap_or_default().to_string();
    assert_allowed_network_url(&url, "webview", "scrape")?;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let events = app.state::<Backend>().events.clone();
        let payload = match scrape(&app, &url, None).await {
            Ok(Some(html)) => value!({ "state": "did-finish-load", "html": html, "url": url }),
            Ok(None) => {
                value!({ "state": "did-fail-load", "error": "Request timed out", "url": url })
            }
            Err(error) => value!({ "state": "did-fail-load", "error": error, "url": url }),
        };
        emit(&events, payload);
    });
    json(())
}

/// The page's HTML after it finished loading in a hidden window. `None` when it did not
/// finish in time. `click` is a script to run once loaded; the HTML is read a second later.
async fn scrape(app: &AppHandle, url: &str, click: Option<&str>) -> Result<Option<String>, String> {
    let url = assert_allowed_network_url(url, "webview", "scrape")?;
    let (loaded, finished) = oneshot::channel::<()>();
    let loaded = Mutex::new(Some(loaded));
    let window = WebviewWindowBuilder::new(
        app,
        format!("scrape-{}", uuid::Uuid::new_v4().simple()),
        WebviewUrl::External(url),
    )
    .visible(false)
    .on_navigation(navigation_allowed)
    .on_page_load(move |_, payload| {
        if payload.event() == PageLoadEvent::Finished
            && let Some(loaded) = loaded.lock().ok().and_then(|mut sender| sender.take())
        {
            let _ = loaded.send(());
        }
    })
    .build()
    .map_err(|error| error.to_string())?;
    let result = async {
        if !matches!(
            tokio::time::timeout(LOAD_TIMEOUT, finished).await,
            Ok(Ok(()))
        ) {
            return Ok(None);
        }
        if let Some(script) = click {
            window.eval(script).map_err(|error| error.to_string())?;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let (sender, answer) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        window
            .as_ref()
            .eval_with_callback(INNER_HTML, move |html| {
                if let Some(sender) = sender.lock().ok().and_then(|mut sender| sender.take()) {
                    let _ = sender.send(html);
                }
            })
            .map_err(|error| error.to_string())?;
        let json = tokio::time::timeout(EVAL_TIMEOUT, answer)
            .await
            .map_err(|_| "Timed out reading the page".to_string())?
            .map_err(|error| error.to_string())?;
        serde_json::from_str::<String>(&json)
            .map(Some)
            .map_err(|error| error.to_string())
    }
    .await;
    let _ = window.destroy();
    result
}

/// What the TED and Audible providers do on any failure: carry on with an empty page.
async fn page_or_empty(app: &AppHandle, url: &str) -> String {
    match scrape(app, url, None).await {
        Ok(html) => html.unwrap_or_default(),
        Err(error) => {
            eprintln!("[providers] failed to scrape {url}: {error}");
            String::new()
        }
    }
}

/// `youtube-provider-videos`: an unavailable page is an empty channel, any other failure
/// answers nothing.
async fn youtube_videos(app: &AppHandle, channel: &Value) -> IpcResult {
    let url = youtube::videos_url(channel.as_str().unwrap_or_default());
    match scrape(app, &url, None).await {
        Ok(html) => json(youtube::extract_channel(&html.unwrap_or_default())),
        Err(error) => {
            eprintln!("[providers] YouTube videos failed: {error}");
            Ok(Value::Null)
        }
    }
}

async fn ted_ideas(app: &AppHandle) -> IpcResult {
    ted::extract_ideas(&page_or_empty(app, ted::IDEAS_URL).await).and_then(json)
}

async fn ted_download_talk(app: &AppHandle, url: &Value) -> IpcResult {
    let url = url.as_str().unwrap_or_default();
    if !ted::is_talk_url(url) {
        return Ok(Value::Null);
    }
    match scrape(app, url, Some(CLICK_SEND)).await? {
        Some(html) => ted::extract_talk_links(&html).and_then(json),
        None => Err(format!("Failed to load {url}")),
    }
}

async fn audible_categories(app: &AppHandle) -> IpcResult {
    audible::extract_categories(&page_or_empty(app, &audible::categories_url()).await)
        .and_then(json)
}

async fn audible_bestsellers(app: &AppHandle, params: &Value) -> IpcResult {
    let (url, page) = audible::bestsellers_url(params);
    audible::bestsellers(&page_or_empty(app, &url).await, page).and_then(json)
}
