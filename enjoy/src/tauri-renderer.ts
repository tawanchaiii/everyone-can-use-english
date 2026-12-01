// Tauri entry: install window.__ENJOY_APP__ from the unchanged Electron preload
// ("electron" resolves to src/renderer/platform/electron-shim.ts), then start the renderer.
import "./preload";
import "./renderer/platform/tauri-window-drag";
import "./renderer/platform/tauri-file-drop";
import "./renderer";
