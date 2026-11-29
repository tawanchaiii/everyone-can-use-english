//! Rust backend of the Enjoy desktop app. It replaces the Electron main process:
//! the renderer's unchanged preload calls `ipc_invoke` with the same channel names.

mod ipc;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let result = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![ipc::ipc_invoke])
        .run(tauri::generate_context!());
    if let Err(error) = result {
        eprintln!("Enjoy failed to start: {error}");
        std::process::exit(1);
    }
}
