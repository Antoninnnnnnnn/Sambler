// Key-capture field for the global shortcut. Produces classic Tauri
// accelerator syntax ("Ctrl+Shift+F2") as well as Windows single-key
// Push-to-Talk shortcuts ("RightCtrl", "RightAlt", "RightShift", "CapsLock",
// "F13"–"F24"). Tab still leaves the field (no keyboard trap) and Escape cancels.

import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { fmt, useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import { useBridge } from "../ipc/bridge";
import { DEFAULT_SHORTCUT, type CommandError } from "../ipc/contract";
import { shortcutRejectionText, shortcutSaveErrorText } from "../labels/fr";
import {
  captureShortcut,
  formatShortcut,
  rightModifierToken,
  sameShortcut,
  type ShortcutRejection,
} from "../lib/shortcut";
import { usePlatformInfo } from "../state/platform";
import { FieldError, Keys } from "./controls";
import { Glyph } from "./Icon";
import "./ShortcutField.css";

const WINDOWS_PRESET_VALUES = [DEFAULT_SHORTCUT, "Alt+Space", "RightCtrl", "RightAlt", "CapsLock"] as const;
const LINUX_PRESET_VALUES = ["Ctrl+Super", "Alt+Space", "RightCtrl", "RightAlt", "CapsLock"] as const;
const MACOS_PRESET_VALUES = ["Ctrl+Cmd", "RightOption", "RightCmd", "Alt+Space", "RightCtrl"] as const;

interface Props {
  value: string;
  /** Save the new accelerator; resolves false when the native side refused it. */
  onChange: (accelerator: string) => Promise<boolean>;
  /** Error of the last refused save (the old shortcut stays active). */
  error?: CommandError;
  label?: string;
}

export function ShortcutField({ value, onChange, error, label }: Props) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const os = platform.os;
  const presetValues =
    os === "macos" ? MACOS_PRESET_VALUES : os === "linux" ? LINUX_PRESET_VALUES : WINDOWS_PRESET_VALUES;
  const m = useMessages(COMMON).shortcut;
  const bridge = useBridge();
  const announce = useAnnounce();
  const [capturing, setCapturing] = useState(false);
  const [held, setHeld] = useState<string[]>([]);
  const [rejection, setRejection] = useState<ShortcutRejection | null>(null);
  const [saving, setSaving] = useState(false);
  const captureRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const refocusButton = useRef(false);
  const soloRight = useRef<string | null>(null);
  const ctrlLeftDownAt = useRef<number | null>(null);
  const heldRef = useRef<string[]>([]);
  const heldCodes = useRef<Set<string>>(new Set());
  const capturePaused = useRef(false);
  const bridgeRef = useRef(bridge);
  bridgeRef.current = bridge;
  const id = useId();
  const resolvedLabel = label === undefined ? m.labelDefault : label;

  const updateHeld = (next: string[]) => {
    heldRef.current = next;
    setHeld(next);
  };

  const syncNativeCapture = (active: boolean) => {
    if (capturePaused.current === active) return;
    capturePaused.current = active;
    void bridgeRef.current.invoke("set_shortcut_capture", { active }).catch(() => {
      // Graceful no-op when command is absent (older native build or dev preview).
    });
  };

  useEffect(() => {
    syncNativeCapture(capturing);
    if (capturing) {
      captureRef.current?.focus();
    } else if (refocusButton.current) {
      refocusButton.current = false;
      buttonRef.current?.focus();
    }
  }, [capturing]);

  useEffect(() => () => syncNativeCapture(false), []);

  const stopCapture = (refocus: boolean) => {
    refocusButton.current = refocus;
    soloRight.current = null;
    ctrlLeftDownAt.current = null;
    heldCodes.current.clear();
    syncNativeCapture(false);
    setCapturing(false);
    updateHeld([]);
  };

  const reject = (reason: ShortcutRejection) => {
    soloRight.current = null;
    updateHeld([]);
    setRejection(reason);
    announce(announcement(shortcutRejectionText(reason, locale, os)));
  };

  const save = async (accelerator: string) => {
    if (sameShortcut(accelerator, value, os)) return;
    setSaving(true);
    const ok = await onChange(accelerator);
    setSaving(false);
    announce(
      announcement(
        ok ? fmt(m.savedAnnounce, { shortcut: formatShortcut(accelerator, locale, os) }) : m.saveFailedAnnounce,
      ),
    );
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const plain = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey;
    if (event.key === "Tab" && !event.ctrlKey && !event.altKey && !event.metaKey) {
      stopCapture(false);
      return; // let the focus move on
    }
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape" && plain) {
      setRejection(null);
      stopCapture(true);
      return;
    }
    if (event.repeat) return;
    const altGraph = event.getModifierState?.("AltGraph") ?? false;
    const result = captureShortcut(
      {
        key: event.key,
        code: event.code,
        ctrlKey: event.ctrlKey,
        altKey: event.altKey,
        shiftKey: event.shiftKey,
        metaKey: event.metaKey,
        altGraph,
      },
      os,
    );
    if (result.status === "pending") {
      setRejection(null);
      const rightToken = rightModifierToken(event.code, os);
      const isAltGraph = event.key === "AltGraph" || altGraph;
      const previousCodes = heldCodes.current;
      // On Windows AZERTY/European layouts, pressing AltGr emits a synthetic
      // ControlLeft keydown immediately before AltRight (AltGraph).
      const onlyEmpty = previousCodes.size === 0;
      const onlySyntheticCtrlLeft =
        rightToken === "RightAlt" &&
        isAltGraph &&
        previousCodes.size === 1 &&
        previousCodes.has("ControlLeft") &&
        ctrlLeftDownAt.current !== null &&
        Math.abs(event.timeStamp - ctrlLeftDownAt.current) < 50;
      const single =
        rightToken !== null &&
        result.modifiers.length === 1 &&
        result.modifiers[0] === rightToken &&
        (onlyEmpty || onlySyntheticCtrlLeft)
          ? rightToken
          : null;
      soloRight.current = single;
      if (event.code === "ControlLeft") {
        ctrlLeftDownAt.current = event.timeStamp;
      }
      if (event.code) previousCodes.add(event.code);
      updateHeld(result.modifiers);
    } else if (result.status === "rejected") {
      reject(result.reason);
    } else {
      soloRight.current = null;
      setRejection(null);
      stopCapture(true);
      void save(result.accelerator);
    }
  };

  const onKeyUp = (event: KeyboardEvent<HTMLDivElement>) => {
    event.preventDefault();
    if (event.code) heldCodes.current.delete(event.code);
    if (event.code === "ControlLeft") ctrlLeftDownAt.current = null;
    const pendingRight = soloRight.current;
    // Ignore the synthetic ControlLeft release paired with Windows AltGr so
    // releasing AltGr reliably commits RightAlt instead of modifier-only.
    if (pendingRight === "RightAlt" && event.code === "ControlLeft") {
      return;
    }
    if (pendingRight && rightModifierToken(event.code, os) === pendingRight) {
      soloRight.current = null;
      setRejection(null);
      stopCapture(true);
      void save(pendingRight);
      return;
    }
    const released = !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey;
    if (heldRef.current.length > 0 && released) {
      const onlyMeta =
        heldRef.current.length === 1 &&
        (heldRef.current[0] === "Win" || heldRef.current[0] === "Cmd" || heldRef.current[0] === "Super");
      reject(onlyMeta ? "windows-key" : "modifier-only");
    } else if (!released && heldRef.current.length > 0) {
      const remaining: string[] = [];
      if (event.ctrlKey) remaining.push("Ctrl");
      if (event.altKey) remaining.push("Alt");
      if (event.shiftKey) remaining.push("Shift");
      if (event.metaKey) remaining.push(os === "macos" ? "Cmd" : os === "linux" ? "Super" : "Win");
      updateHeld(remaining);
    }
  };

  const describedBy = [`${id}-hint`, rejection ? `${id}-rejection` : "", error ? `${id}-error` : ""]
    .filter(Boolean)
    .join(" ");

  return (
    <div className="shortcut" role="group" aria-labelledby={`${id}-label`} data-testid="shortcut-field">
      <span id={`${id}-label`} className="field__label">
        {resolvedLabel}
      </span>
      {capturing ? (
        <div
          ref={captureRef}
          className={rejection ? "shortcut__capture shortcut__capture--invalid" : "shortcut__capture"}
          role="textbox"
          aria-label={m.captureAria}
          aria-describedby={describedBy}
          aria-invalid={rejection ? true : undefined}
          tabIndex={0}
          onKeyDown={onKeyDown}
          onKeyUp={onKeyUp}
          onBlur={() => stopCapture(false)}
          data-testid="shortcut-capture"
        >
          {held.length > 0 ? (
            <Keys shortcut={[...held, "…"].join("+")} />
          ) : (
            <span className="shortcut__placeholder">{m.capturePlaceholder}</span>
          )}
        </div>
      ) : (
        <div className="shortcut__current">
          <span className="shortcut__value" data-testid="shortcut-value">
            <Keys shortcut={value} />
          </span>
          <button
            ref={buttonRef}
            type="button"
            className="btn btn--sm"
            onClick={() => {
              if (saving) return;
              setRejection(null);
              setCapturing(true);
            }}
            aria-describedby={describedBy}
            aria-disabled={saving || undefined}
          >
            <Glyph name="keyboard" />
            {m.changeButton}
          </button>
          {saving ? <span className="hint">{m.saving}</span> : null}
        </div>
      )}
      <div className="shortcut__presets" role="group" aria-label={m.presetsAria}>
        <span className="shortcut__presets-label">{m.presetsLabel}</span>
        {presetValues.map((presetValue) => {
          const active = sameShortcut(value, presetValue, os);
          return (
            <button
              key={presetValue}
              type="button"
              className={active ? "shortcut__preset shortcut__preset--active" : "shortcut__preset"}
              aria-pressed={active}
              disabled={saving}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => {
                setRejection(null);
                if (capturing) stopCapture(false);
                void save(presetValue);
              }}
            >
              {formatShortcut(presetValue, locale, os)}
            </button>
          );
        })}
      </div>
      {/* The rules show while a new combination is typed; screen readers always get them. */}
      <p id={`${id}-hint`} className={capturing ? "hint" : "visually-hidden"}>
        {capturing
          ? os === "macos"
            ? m.hintCapturingMacos
            : os === "linux"
              ? m.hintCapturingLinux
              : m.hintCapturing
          : os === "macos"
            ? m.hintIdleMacos
            : os === "linux"
              ? m.hintIdleLinux
              : m.hintIdle}
      </p>
      {rejection ? <FieldError id={`${id}-rejection`}>{shortcutRejectionText(rejection, locale, os)}</FieldError> : null}
      {error ? <FieldError id={`${id}-error`}>{shortcutSaveErrorText(error, value, locale, os)}</FieldError> : null}
    </div>
  );
}
