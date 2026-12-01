import { useEffect, useRef, useState } from "react";

/** Window event that carries files dropped from the OS, with their paths. */
export const FILE_DROP_EVENT = "enjoy:file-drop";

export type FileDrop = { type: "over" | "leave" | "drop"; paths: string[] };

/**
 * Calls `onDrop` with the paths of files dropped on the window while `enabled`,
 * and returns whether files are being dragged over it.
 */
export const useFileDrop = (enabled: boolean, onDrop: (paths: string[]) => void) => {
  const [over, setOver] = useState(false);
  const latest = useRef(onDrop);
  latest.current = onDrop;

  useEffect(() => {
    setOver(false);
    if (!enabled) return;
    const listener = (event: Event) => {
      const { type, paths } = (event as CustomEvent<FileDrop>).detail;
      setOver(type === "over");
      if (type === "drop") latest.current(paths);
    };
    window.addEventListener(FILE_DROP_EVENT, listener);
    return () => window.removeEventListener(FILE_DROP_EVENT, listener);
  }, [enabled]);

  return over;
};
