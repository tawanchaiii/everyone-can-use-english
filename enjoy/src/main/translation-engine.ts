import { ipcMain, type BrowserWindow } from "electron";
import { createLearningIpcGuard } from "@main/learning/ipc-guard";
import {
  machineTranslateCommand,
  resolveTranslationEngine,
} from "../commands/machine-translate.command";

const TRANSLATE_CHANNEL = "translation-engine-translate";

// Local MT servers (rapid-mlx, LM Studio) reject browser CORS by default,
// so the request runs in the main process instead of the renderer.
export function registerTranslationEngineIpc(window: BrowserWindow, expectedUrl: string): void {
  const guard = createLearningIpcGuard({ webContentsId: window.webContents.id, expectedUrl });
  ipcMain.removeHandler(TRANSLATE_CHANNEL);
  ipcMain.handle(TRANSLATE_CHANNEL, (event, text: unknown, nativeLanguage: unknown, saved: unknown) => {
    guard.assertSender(event);
    if (typeof text !== "string" || typeof nativeLanguage !== "string") {
      throw new Error("invalid_translation_request");
    }
    const engine = resolveTranslationEngine(saved);
    if (!/^https?:\/\//iu.test(engine.baseUrl)) throw new Error("invalid_translation_engine_url");
    return machineTranslateCommand(text, nativeLanguage, engine);
  });
}
