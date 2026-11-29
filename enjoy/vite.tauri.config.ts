import path from "path";
import { defineConfig, mergeConfig, type ConfigEnv, type UserConfig } from "vite";
import rendererConfig from "./vite.renderer.config";

// The Tauri frontend is the Electron renderer plus the unchanged preload, with
// "electron" swapped for a shim over Tauri invoke/events (ADR-002, ADR-003).
export default defineConfig(async (env) => {
  const forgeEnv = { ...env, root: __dirname, forgeConfigSelf: { name: "tauri_window" } } as ConfigEnv<"renderer">;
  const base = (await (rendererConfig as (env: ConfigEnv<"renderer">) => UserConfig | Promise<UserConfig>)(forgeEnv));
  return mergeConfig(base, {
    // A cache of its own, so the Electron dev server's optimized deps never go stale under it.
    cacheDir: "node_modules/.vite-tauri",
    server: { port: 1420, strictPort: true },
    build: {
      outDir: ".vite/tauri",
      rollupOptions: { input: path.resolve(__dirname, "tauri.html") },
    },
    resolve: {
      alias: {
        electron: path.resolve(__dirname, "src/renderer/platform/electron-shim.ts"),
      },
    },
  } satisfies UserConfig);
});
