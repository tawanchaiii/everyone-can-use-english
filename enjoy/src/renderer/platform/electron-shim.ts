// Stand-in for the "electron" module when src/preload.ts runs inside Tauri.
// vite.tauri.config.ts aliases "electron" to this file, so the preload keeps its
// exact channel names and argument order, and every call reaches the Rust
// dispatcher `ipc_invoke` (src-tauri/src/ipc.rs).
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

type Listener = (event: IpcRendererEvent, ...args: unknown[]) => void;

export type IpcRendererEvent = { sender: null; senderId: 0 };

const EVENT: IpcRendererEvent = { sender: null, senderId: 0 };

// Electron rejects ipcRenderer.invoke with this prefix; renderer code sees the same message.
const remoteError = (channel: string, error: unknown) =>
  new Error(`Error invoking remote method '${channel}': Error: ${error instanceof Error ? error.message : String(error)}`);

const listeners = new Map<string, Map<Listener, Promise<UnlistenFn>>>();

const subscribe = (channel: string, listener: Listener) => {
  const byListener = listeners.get(channel) ?? new Map<Listener, Promise<UnlistenFn>>();
  listeners.set(channel, byListener);
  if (byListener.has(listener)) return;
  // Rust emits each event's arguments as one JSON array, mirroring webContents.send(channel, ...args).
  byListener.set(
    listener,
    listen<unknown[]>(channel, (event) => listener(EVENT, ...(Array.isArray(event.payload) ? event.payload : [event.payload])))
  );
};

const unsubscribe = (channel: string, listener?: Listener) => {
  const byListener = listeners.get(channel);
  if (!byListener) return;
  for (const [candidate, unlisten] of byListener) {
    if (listener && candidate !== listener) continue;
    void unlisten.then((stop) => stop());
    byListener.delete(candidate);
  }
};

// Structured clone carried ArrayBuffers to Electron; JSON cannot, so binary
// arguments travel as {"$base64": "..."}, the same tag the IPC recorder uses.
const toBase64 = (bytes: Uint8Array) => {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
};

const encodeArg = (value: unknown): unknown => {
  if (value instanceof ArrayBuffer) return { $base64: toBase64(new Uint8Array(value)) };
  if (ArrayBuffer.isView(value)) return { $base64: toBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)) };
  if (Array.isArray(value)) return value.map(encodeArg);
  if (value && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, encodeArg(item)]));
  }
  return value;
};

export const ipcRenderer = {
  invoke: (channel: string, ...args: unknown[]) =>
    invoke("ipc_invoke", { channel, args: args.map(encodeArg) }).catch((error) => {
      throw remoteError(channel, error);
    }),
  send: (channel: string, ...args: unknown[]) => {
    void invoke("ipc_invoke", { channel, args: args.map(encodeArg) }).catch((error) => console.error(remoteError(channel, error)));
  },
  on: (channel: string, listener: Listener) => {
    subscribe(channel, listener);
    return ipcRenderer;
  },
  once: (channel: string, listener: Listener) => {
    const wrapped: Listener = (event, ...args) => {
      unsubscribe(channel, wrapped);
      listener(event, ...args);
    };
    subscribe(channel, wrapped);
    return ipcRenderer;
  },
  removeListener: (channel: string, listener: Listener) => {
    unsubscribe(channel, listener);
    return ipcRenderer;
  },
  removeAllListeners: (channel: string) => {
    unsubscribe(channel);
    return ipcRenderer;
  },
};

export const contextBridge = {
  exposeInMainWorld: (key: string, api: unknown) => {
    (window as unknown as Record<string, unknown>)[key] = api;
  },
};
