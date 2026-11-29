// WKWebView ignores `-webkit-app-region: drag`, which the renderer's
// `.draggable-region` class relies on. Start a native window drag instead,
// and keep `.non-draggable-region` and interactive controls clickable.
import { getCurrentWindow } from "@tauri-apps/api/window";

const INTERACTIVE = "button, a, input, textarea, select, [role='button'], .non-draggable-region";

document.addEventListener("mousedown", (event) => {
  if (event.button !== 0 || !(event.target instanceof Element)) return;
  if (!event.target.closest(".draggable-region") || event.target.closest(INTERACTIVE)) return;
  const window = getCurrentWindow();
  if (event.detail === 2) {
    void window.toggleMaximize();
  } else {
    void window.startDragging();
  }
});
