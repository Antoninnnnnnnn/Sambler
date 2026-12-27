// Sambler's own title bar (the native one is off on Windows/Linux:
// `decorations: false`). On macOS (`TitleBarStyle::Overlay`), native traffic
// lights live on the left so we reserve 78px and omit the custom controls.

import { useEffect, useState, type ReactNode } from "react";
import { useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { useBridge } from "../ipc/bridge";
import { usePlatformInfo } from "../state/platform";
import { AppMark, Glyph } from "./Icon";
import "./TitleBar.css";

export function TitleBar({ children, showBrand = false }: { children?: ReactNode; showBrand?: boolean }) {
  const { appWindow } = useBridge();
  const { platform } = usePlatformInfo();
  const isMac = platform.os === "macos";
  const m = useMessages(COMMON).titleBar;
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (isMac) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const sync = () => {
      appWindow
        .isMaximized()
        .then((value) => {
          if (!disposed) setMaximized(value);
        })
        .catch(() => {});
    };
    sync();
    appWindow
      .onResized(sync)
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [appWindow, isMac]);

  return (
    <header className={isMac ? "titlebar titlebar--macos" : "titlebar"} data-tauri-drag-region="deep">
      {showBrand ? (
        <p className="titlebar__brand">
          <AppMark />
          <span>Sambler</span>
        </p>
      ) : null}
      <div className="titlebar__slot">{children}</div>
      {!isMac ? (
        <div className="titlebar__controls" role="group" aria-label={m.windowControls}>
          <button
            type="button"
            className="titlebar__button"
            aria-label={m.minimizeAria}
            title={m.minimizeTitle}
            onClick={() => void appWindow.minimize().catch(() => {})}
          >
            <Glyph name="minimize" />
          </button>
          <button
            type="button"
            className="titlebar__button"
            aria-label={maximized ? m.restoreAria : m.maximizeAria}
            title={maximized ? m.restoreTitle : m.maximizeTitle}
            onClick={() => void appWindow.toggleMaximize().catch(() => {})}
          >
            <Glyph name={maximized ? "restore" : "maximize"} />
          </button>
          <button
            type="button"
            className="titlebar__button titlebar__button--close"
            aria-label={m.closeAria}
            title={m.closeTitle}
            onClick={() => void appWindow.close().catch(() => {})}
          >
            <Glyph name="close" />
          </button>
        </div>
      ) : null}
    </header>
  );
}
