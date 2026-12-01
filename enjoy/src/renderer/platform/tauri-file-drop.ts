// Tauri takes files dropped from the OS before the webview sees them, so HTML drop
// events carry no files. Re-dispatch each drag as a window event with real paths,
// which the shared renderer listens for through `useFileDrop`.
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { FILE_DROP_EVENT, type FileDrop } from "@renderer/hooks/use-file-drop";

void getCurrentWebview().onDragDropEvent(({ payload }) => {
  const detail: FileDrop =
    payload.type === "drop"
      ? { type: "drop", paths: payload.paths }
      : { type: payload.type === "leave" ? "leave" : "over", paths: [] };
  window.dispatchEvent(new CustomEvent(FILE_DROP_EVENT, { detail }));
});
