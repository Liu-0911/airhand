import { useEffect, useState } from "react";
import { api } from "./api";
import { t } from "./i18n";

type KeyboardLock = { lock(): Promise<void>; unlock(): void };

// A blur in the previous tab must finish releasing the native grab before the new tab acquires it.
let pending = Promise.resolve();

export function useShortcutCapture(screen: HTMLElement, label: string, enabled: boolean): string {
  const [error, setError] = useState("");
  useEffect(() => {
    setError("");
    if (!enabled || !screen) return;
    const doc = screen.ownerDocument;
    const win = doc.defaultView!;
    const keyboard = (win.navigator as Navigator & { keyboard?: KeyboardLock }).keyboard;
    let requested = false;
    let disposed = false;
    const set = (on: boolean) => {
      if (on === requested) return;
      requested = on;
      pending = pending.then(async () => {
        if (on && (!requested || disposed)) return;
        if (api.setShortcutCapture) {
          await api.setShortcutCapture(label, on);
        } else if (!on) {
          keyboard?.unlock();
        } else if (doc.fullscreenElement && keyboard) {
          await keyboard.lock();
        } else {
          setError(t("session.shortcutFullscreen"));
          return;
        }
        if (on && !disposed) setError("");
      }).catch(e => {
        if (on && !disposed) setError(t("session.shortcutFailed") + " · " + String(e));
      });
    };
    const sync = () => set(doc.hasFocus() && doc.activeElement === screen);
    const release = () => set(false);
    const fullscreen = () => { release(); sync(); };
    screen.addEventListener("focus", sync);
    screen.addEventListener("blur", release);
    win.addEventListener("focus", sync);
    win.addEventListener("blur", release);
    doc.addEventListener("fullscreenchange", fullscreen);
    sync();
    return () => {
      disposed = true;
      release();
      screen.removeEventListener("focus", sync);
      screen.removeEventListener("blur", release);
      win.removeEventListener("focus", sync);
      win.removeEventListener("blur", release);
      doc.removeEventListener("fullscreenchange", fullscreen);
    };
  }, [screen, label, enabled]);
  return error;
}
