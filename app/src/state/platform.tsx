// Runtime platform metadata (`get_platform_info`) and the Linux Wayland setup
// card shown when Wayland runs in auto-copy or insert-only mode.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { FieldError, useFlag } from "../components/controls";
import { Glyph } from "../components/Icon";
import { Notice } from "../components/Notice";
import { useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { useBridge } from "../ipc/bridge";
import { DEFAULT_PLATFORM_INFO, type PlatformInfo } from "../ipc/contract";

export const WAYLAND_ENABLE_COMMAND = "sudo sambler-setup-wayland enable";
export const WAYLAND_DISABLE_COMMAND = "sudo sambler-setup-wayland disable";

export interface PlatformContextValue {
  platform: PlatformInfo;
  refresh: () => Promise<PlatformInfo>;
}

const DEFAULT_CONTEXT: PlatformContextValue = {
  platform: DEFAULT_PLATFORM_INFO,
  refresh: async () => DEFAULT_PLATFORM_INFO,
};

const PlatformContext = createContext<PlatformContextValue>(DEFAULT_CONTEXT);

function initialPlatformInfo(): PlatformInfo {
  if (typeof navigator !== "undefined") {
    const plat = navigator.platform ?? "";
    if (/\bmac/i.test(plat)) {
      return {
        ...DEFAULT_PLATFORM_INFO,
        os: "macos",
        displayServer: "macos",
      };
    }
    if (/linux/i.test(plat)) {
      return {
        ...DEFAULT_PLATFORM_INFO,
        os: "linux",
        displayServer: "unknown",
        a11yEnabled: true,
      };
    }
  }
  return DEFAULT_PLATFORM_INFO;
}

function restoreScreenFocus(): void {
  const target =
    document.querySelector<HTMLElement>("[data-screen-title]") ??
    document.querySelector<HTMLElement>("h1") ??
    document.getElementById("main");
  target?.focus();
}

function samePlatformInfo(a: PlatformInfo, b: PlatformInfo): boolean {
  return (
    a.os === b.os &&
    a.displayServer === b.displayServer &&
    a.waylandInputMode === b.waylandInputMode &&
    a.evdevReadable === b.evdevReadable &&
    a.uinputWritable === b.uinputWritable &&
    a.portalShortcutsAvailable === b.portalShortcutsAvailable &&
    (a.a11yEnabled ?? null) === (b.a11yEnabled ?? null) &&
    (a.accessibilityGranted ?? null) === (b.accessibilityGranted ?? null) &&
    (a.microphonePermission ?? null) === (b.microphonePermission ?? null)
  );
}

export function PlatformProvider({ children }: { children: ReactNode }) {
  const bridge = useBridge();
  const [platform, setPlatform] = useState<PlatformInfo>(initialPlatformInfo);
  const platformRef = useRef<PlatformInfo>(platform);
  platformRef.current = platform;

  const refresh = useCallback(async (): Promise<PlatformInfo> => {
    try {
      const info = await bridge.invoke("get_platform_info");
      if (info && typeof info.os === "string") {
        setPlatform((current) => (samePlatformInfo(current, info) ? current : info));
        return info;
      }
    } catch {
      // Safe fallback when the command is absent (older native builds or minimal test bridges).
    }
    return platformRef.current;
  }, [bridge]);

  useEffect(() => {
    let active = true;
    void bridge
      .invoke("get_platform_info")
      .then((info) => {
        if (active && info && typeof info.os === "string") {
          setPlatform((current) => (samePlatformInfo(current, info) ? current : info));
        }
      })
      .catch(() => {
        // Keep initial platform info silently.
      });
    return () => {
      active = false;
    };
  }, [bridge]);

  useEffect(() => {
    document.documentElement.dataset.os = platform.os;
  }, [platform.os]);

  useEffect(() => {
    return () => {
      delete document.documentElement.dataset.os;
    };
  }, []);

  useEffect(() => {
    if (platform.os !== "macos") return;
    const onFocus = () => {
      void refresh();
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void refresh();
      }
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [platform.os, refresh]);

  const value = useMemo<PlatformContextValue>(() => ({ platform, refresh }), [platform, refresh]);
  return <PlatformContext.Provider value={value}>{children}</PlatformContext.Provider>;
}

export function usePlatformInfo(): PlatformContextValue {
  return useContext(PlatformContext);
}

/** True on Linux Wayland when full Hold + auto-paste is not yet active. */
export function needsWaylandSetup(platform: PlatformInfo): boolean {
  return (
    platform.os === "linux" &&
    platform.displayServer === "wayland" &&
    platform.waylandInputMode !== "full"
  );
}

/**
 * Discreet card explaining Linux Wayland auto-copy (Ctrl+V) mode and the
 * reversible `sambler-setup-wayland` command to unlock full Hold + auto-paste.
 */
export function WaylandSetupCard({ headingLevel = 2 }: { headingLevel?: 2 | 3 }) {
  const { platform, refresh } = usePlatformInfo();
  const bridge = useBridge();
  const m = useMessages(COMMON).waylandSetup;
  const announce = useAnnounce();
  const [copied, raiseCopied] = useFlag(2200);
  const [copyFailed, setCopyFailed] = useState(false);
  const [checking, setChecking] = useState(false);

  if (!needsWaylandSetup(platform)) return null;

  const insertOnly = platform.waylandInputMode === "insert-only";

  const copyCommand = async () => {
    setCopyFailed(false);
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(WAYLAND_ENABLE_COMMAND);
        raiseCopied();
        announce(announcement(m.copiedAnnounce));
        return;
      }
    } catch {
      // Fall through to native clipboard IPC fallback.
    }
    try {
      await bridge.invoke("copy_setup_command", { command: WAYLAND_ENABLE_COMMAND });
      raiseCopied();
      announce(announcement(m.copiedAnnounce));
    } catch {
      setCopyFailed(true);
    }
  };

  const checkAgain = async () => {
    if (checking) return;
    setChecking(true);
    try {
      const next = await refresh();
      const full = next.waylandInputMode === "full";
      announce(
        announcement(
          full ? m.checkedFullAnnounce : m.checkedStillLimitedAnnounce,
        ),
      );
      if (full) {
        window.setTimeout(restoreScreenFocus, 0);
      }
    } finally {
      setChecking(false);
    }
  };

  return (
    <Notice
      tone="info"
      headingLevel={headingLevel}
      title={insertOnly ? m.titleInsertOnly : m.title}
      testId="wayland-setup-card"
      actions={
        <>
          <button type="button" className="btn btn--sm" onClick={() => void copyCommand()}>
            <Glyph name={copied ? "check" : "copy"} />
            {copied ? m.copiedCommand : m.copyCommand}
          </button>
          <button
            type="button"
            className="btn btn--sm btn--ghost"
            onClick={() => void checkAgain()}
            aria-disabled={checking || undefined}
          >
            {checking ? m.checking : m.checkAgain}
          </button>
        </>
      }
    >
      <p>{insertOnly ? m.descriptionInsertOnly : m.descriptionFallback}</p>
      <pre
        aria-label={m.commandLabel}
        style={{
          margin: "0.25rem 0",
          padding: "0.5rem 0.75rem",
          background: "var(--surface-2)",
          border: "1px solid var(--border)",
          borderRadius: "var(--radius-sm)",
          fontSize: "var(--text-sm)",
          overflowX: "auto",
          userSelect: "all",
        }}
      >
        <code>{WAYLAND_ENABLE_COMMAND}</code>
      </pre>
      <p className="hint">{m.keystrokeAccessNote}</p>
      <p className="hint">
        {m.reversibleHint} <code>{WAYLAND_DISABLE_COMMAND}</code>
      </p>
      {copyFailed ? <FieldError>{m.copyFailed}</FieldError> : null}
    </Notice>
  );
}

/** Discreet notice shown on Linux when AT-SPI2 desktop accessibility is disabled or unavailable. */
export function LinuxA11yNotice({ headingLevel = 2 }: { headingLevel?: 2 | 3 }) {
  const { platform } = usePlatformInfo();
  const m = useMessages(COMMON).waylandSetup;

  if (platform.os !== "linux" || platform.a11yEnabled === true) return null;

  return (
    <Notice tone="warning" headingLevel={headingLevel} title={m.a11yNoticeTitle} testId="linux-a11y-notice">
      <p>{m.a11yNoticeBody}</p>
    </Notice>
  );
}

/** True on macOS when Accessibility or Microphone permission is missing. */
export function needsMacPermissions(platform: PlatformInfo): boolean {
  return (
    platform.os === "macos" &&
    (platform.accessibilityGranted === false || platform.microphonePermission === "denied")
  );
}

/**
 * Discreet card shown on macOS when Accessibility or Microphone permission is
 * missing, linking straight to the matching System Settings pane with a live
 * re-check button that also arms the CGEventTap hook once Accessibility is granted.
 */
export function MacPermissionsCard({ headingLevel = 2 }: { headingLevel?: 2 | 3 }) {
  const { platform, refresh } = usePlatformInfo();
  const bridge = useBridge();
  const m = useMessages(COMMON).macPermissions;
  const announce = useAnnounce();
  const [checking, setChecking] = useState(false);
  const needed = needsMacPermissions(platform);
  const wasNeededRef = useRef(needed);
  const manualClearHandledRef = useRef(false);

  useEffect(() => {
    const wasNeeded = wasNeededRef.current;
    wasNeededRef.current = needed;
    if (needed) {
      manualClearHandledRef.current = false;
      return;
    }
    if (wasNeeded && !needed) {
      if (manualClearHandledRef.current) {
        manualClearHandledRef.current = false;
        return;
      }
      announce(announcement(m.checkedOkAnnounce));
      const active = document.activeElement;
      const lostFocus =
        !active ||
        active === document.body ||
        active === document.documentElement ||
        Boolean(active.closest?.('[data-testid="mac-permissions-card"]'));
      if (lostFocus) {
        window.setTimeout(restoreScreenFocus, 0);
      }
    }
  }, [needed, announce, m.checkedOkAnnounce]);

  if (!needed) return null;

  const missingAccessibility = platform.accessibilityGranted === false;
  const micDenied = platform.microphonePermission === "denied";

  const title =
    missingAccessibility && micDenied
      ? m.titleBoth
      : micDenied
        ? m.titleMicrophone
        : m.titleAccessibility;

  const checkAgain = async () => {
    if (checking) return;
    setChecking(true);
    manualClearHandledRef.current = true;
    try {
      const next = await refresh();
      const stillMissing = needsMacPermissions(next);
      announce(
        announcement(
          stillMissing ? m.checkedStillMissingAnnounce : m.checkedOkAnnounce,
        ),
      );
      if (!stillMissing) {
        window.setTimeout(restoreScreenFocus, 0);
      } else {
        manualClearHandledRef.current = false;
      }
    } catch {
      manualClearHandledRef.current = false;
    } finally {
      setChecking(false);
    }
  };

  return (
    <Notice
      tone={micDenied ? "warning" : "info"}
      headingLevel={headingLevel}
      title={title}
      testId="mac-permissions-card"
      actions={
        <>
          {missingAccessibility ? (
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void bridge.invoke("open_accessibility_settings").catch(() => {})}
            >
              {m.openAccessibility}
              <Glyph name="external" />
            </button>
          ) : null}
          {micDenied ? (
            <button
              type="button"
              className="btn btn--sm"
              onClick={() => void bridge.invoke("open_mic_privacy_settings").catch(() => {})}
            >
              {m.openMicrophone}
              <Glyph name="external" />
            </button>
          ) : null}
          <button
            type="button"
            className="btn btn--sm btn--ghost"
            onClick={() => void checkAgain()}
            aria-disabled={checking || undefined}
          >
            {checking ? m.checking : m.checkAgain}
          </button>
        </>
      }
    >
      {missingAccessibility ? <p>{m.accessibilityBody}</p> : null}
      {micDenied ? <p>{m.microphoneBody}</p> : null}
    </Notice>
  );
}
