// Global shortcut capture and validation (docs/windows/05, "Choix de la combinaison").
// Produces accelerator syntax ("Ctrl+Win", "Alt+Space", "Ctrl+Shift+F2",
// "RightCtrl", ...) parsed by the native keyboard hook. Pure functions: no DOM, no React.

import type { Locale } from "../i18n/locale";
import type { PlatformOs } from "../ipc/contract";

export interface KeyInput {
  key: string;
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  /** `getModifierState("AltGraph")`: AltGr reports as Ctrl+Alt on Windows. */
  altGraph?: boolean;
}

export type ShortcutRejection =
  | "modifier-only"
  | "windows-key"
  | "f12"
  | "ctrl-alt"
  | "macos-option-letter"
  | "needs-modifier"
  | "needs-two-modifiers"
  | "reserved"
  | "unsupported-key";

export type CaptureResult =
  /** Only modifiers held so far: keep listening. */
  | { status: "pending"; modifiers: string[] }
  | { status: "ok"; accelerator: string }
  | { status: "rejected"; reason: ShortcutRejection };

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "AltGraph", "Meta", "OS", "Super", "Hyper"]);

const RIGHT_MODIFIER_BY_CODE: Record<string, string> = {
  ControlRight: "RightCtrl",
  AltRight: "RightAlt",
  ShiftRight: "RightShift",
};

/** Single-key right-hand modifier token for a physical `KeyboardEvent.code`, if any. */
export function rightModifierToken(code: string, os: PlatformOs = "windows"): string | null {
  if (os === "macos") {
    if (code === "AltRight") return "RightOption";
    if (code === "MetaRight") return "RightCmd";
  }
  return RIGHT_MODIFIER_BY_CODE[code] ?? null;
}

type MainKey = { token: string; family: "letter" | "digit" | "function" | "space" };

/**
 * Main key of the combination, layout-aware where Windows virtual keys are:
 * letters follow the character printed on the key (VK_A is the "A" key on
 * AZERTY too), digits and function keys follow the physical key.
 */
function mainKey(input: KeyInput): MainKey | null {
  if (/^[a-z]$/i.test(input.key)) return { token: input.key.toUpperCase(), family: "letter" };
  const letterCode = /^Key([A-Z])$/.exec(input.code);
  if (letterCode && /^\p{L}$/u.test(input.key)) {
    // Non-Latin layouts (a Cyrillic letter, say): fall back to the physical
    // position. Punctuation keys (AZERTY "," on KeyM) are not letters.
    return { token: letterCode[1], family: "letter" };
  }
  const digit = /^Digit([0-9])$/.exec(input.code);
  if (digit) return { token: digit[1], family: "digit" };
  const fn = /^F([1-9]|1[0-9]|2[0-4])$/.exec(input.key) ?? /^F([1-9]|1[0-9]|2[0-4])$/.exec(input.code);
  if (fn) return { token: `F${fn[1]}`, family: "function" };
  if (input.code === "Space" || input.key === " ") return { token: "Space", family: "space" };
  return null;
}

function heldModifiers(input: KeyInput): string[] {
  const mods: string[] = [];
  if (input.ctrlKey) mods.push("Ctrl");
  if (input.altKey) mods.push("Alt");
  if (input.shiftKey) mods.push("Shift");
  return mods;
}

/** Interpret one keydown while the shortcut field is capturing. */
export function captureShortcut(input: KeyInput, os: PlatformOs = "windows"): CaptureResult {
  const isMetaKey = input.key === "Meta" || input.key === "OS" || input.key === "Super";
  const hasMeta = input.metaKey || isMetaKey;
  if (hasMeta) {
    // Allow the dedicated 2-key Ctrl+Win / Ctrl+Super / Ctrl+Cmd chord in either press order.
    const isCtrlWin =
      !input.altKey &&
      !input.shiftKey &&
      !input.altGraph &&
      ((input.ctrlKey && isMetaKey) || (input.metaKey && input.key === "Control"));
    if (isCtrlWin) {
      return {
        status: "ok",
        accelerator: os === "macos" ? "Ctrl+Cmd" : os === "linux" ? "Ctrl+Super" : "Ctrl+Win",
      };
    }
    // Pressing Meta alone first stays pending so Meta -> Ctrl also captures Ctrl+Win / Ctrl+Super / Ctrl+Cmd.
    // On macOS, tapping Right Command alone also commits "RightCmd" on keyup.
    if (isMetaKey && !input.ctrlKey && !input.altKey && !input.shiftKey && !input.altGraph) {
      if (os === "macos" && input.code === "MetaRight") {
        return { status: "pending", modifiers: ["RightCmd"] };
      }
      return { status: "pending", modifiers: [os === "macos" ? "Cmd" : os === "linux" ? "Super" : "Win"] };
    }
    return { status: "rejected", reason: "windows-key" };
  }
  // Right Alt reports as AltGraph (Ctrl+Alt) on French/European Windows layouts.
  // Keep it pending so tapping RightAlt/RightOption alone captures on keyup,
  // while plain LeftCtrl+AltRight (without AltGraph) or AltGr+key rejects as ctrl-alt.
  if (
    input.code === "AltRight" &&
    (input.key === "Alt" || input.key === "AltGraph") &&
    !input.shiftKey &&
    (!input.ctrlKey || input.key === "AltGraph" || input.altGraph)
  ) {
    return { status: "pending", modifiers: [os === "macos" ? "RightOption" : "RightAlt"] };
  }
  if (input.altGraph || input.key === "AltGraph" || (input.ctrlKey && input.altKey)) {
    return { status: "rejected", reason: "ctrl-alt" };
  }
  if (MODIFIER_KEYS.has(input.key)) {
    const right = rightModifierToken(input.code, os);
    const mods = heldModifiers(input);
    if (right && mods.length === 1) {
      return { status: "pending", modifiers: [right] };
    }
    return { status: "pending", modifiers: mods };
  }
  if (input.code === "CapsLock" || input.key === "CapsLock") {
    if (heldModifiers(input).length > 0) return { status: "rejected", reason: "unsupported-key" };
    return { status: "ok", accelerator: "CapsLock" };
  }
  const isMacOptionLetter =
    os === "macos" &&
    input.altKey &&
    !/^[a-z]$/i.test(input.key) &&
    (/^Key[A-Z]$/.test(input.code) ||
      (input.code === "Semicolon" && (input.key === "Dead" || /^\p{L}$/u.test(input.key))));
  if (isMacOptionLetter) {
    return { status: "rejected", reason: "macos-option-letter" };
  }
  const key = mainKey(input);
  if (!key) return { status: "rejected", reason: "unsupported-key" };
  if (key.token === "F12") return { status: "rejected", reason: "f12" };

  const mods = heldModifiers(input);
  if (key.family === "function") {
    const number = Number(key.token.slice(1));
    if (os === "macos" && number > 20) return { status: "rejected", reason: "unsupported-key" };
    if (mods.length === 0 && number <= 12) return { status: "rejected", reason: "needs-modifier" };
    if (input.altKey && key.token === "F4") return { status: "rejected", reason: "reserved" };
  } else if (key.family === "space") {
    // Alt+Space and Ctrl+Space are clean 2-key shortcuts; bare Space and Shift+Space collide with typing.
    if (mods.length === 0) return { status: "rejected", reason: "needs-modifier" };
    if (mods.length === 1 && input.shiftKey) return { status: "rejected", reason: "needs-two-modifiers" };
  } else {
    // Letters and digits: Shift alone types a character, Ctrl or Alt
    // alone collides with application commands (Ctrl+C, Alt+F menus...).
    if (mods.length === 0) return { status: "rejected", reason: "needs-modifier" };
    if (mods.length < 2) return { status: "rejected", reason: "needs-two-modifiers" };
  }
  return { status: "ok", accelerator: [...mods, key.token].join("+") };
}

const DISPLAY_FR: Record<string, string> = {
  CTRL: "Ctrl",
  CONTROL: "Ctrl",
  SHIFT: "Maj",
  ALT: "Alt",
  OPTION: "Alt",
  WIN: "Win",
  WINDOWS: "Win",
  SUPER: "Win",
  META: "Win",
  CMDORCTRL: "Ctrl",
  COMMANDORCONTROL: "Ctrl",
  COMMANDORCTRL: "Ctrl",
  CMDORCONTROL: "Ctrl",
  RIGHTCTRL: "Ctrl Droit",
  RIGHTCONTROL: "Ctrl Droit",
  CONTROLRIGHT: "Ctrl Droit",
  CONTROL_RIGHT: "Ctrl Droit",
  RCTRL: "Ctrl Droit",
  RCONTROL: "Ctrl Droit",
  RIGHTALT: "Alt Droit",
  ALTRIGHT: "Alt Droit",
  ALT_RIGHT: "Alt Droit",
  RALT: "Alt Droit",
  RMENU: "Alt Droit",
  RIGHTSHIFT: "Maj Droit",
  SHIFTRIGHT: "Maj Droit",
  SHIFT_RIGHT: "Maj Droit",
  RSHIFT: "Maj Droit",
  CAPSLOCK: "Verr Maj",
  CAPS: "Verr Maj",
  CAPS_LOCK: "Verr Maj",
  SPACE: "Espace",
  ESCAPE: "Échap",
  ESC: "Échap",
};

const DISPLAY_EN: Record<string, string> = {
  CTRL: "Ctrl",
  CONTROL: "Ctrl",
  SHIFT: "Shift",
  ALT: "Alt",
  OPTION: "Alt",
  WIN: "Win",
  WINDOWS: "Win",
  SUPER: "Win",
  META: "Win",
  CMDORCTRL: "Ctrl",
  COMMANDORCONTROL: "Ctrl",
  COMMANDORCTRL: "Ctrl",
  CMDORCONTROL: "Ctrl",
  RIGHTCTRL: "Right Ctrl",
  RIGHTCONTROL: "Right Ctrl",
  CONTROLRIGHT: "Right Ctrl",
  CONTROL_RIGHT: "Right Ctrl",
  RCTRL: "Right Ctrl",
  RCONTROL: "Right Ctrl",
  RIGHTALT: "Right Alt",
  ALTRIGHT: "Right Alt",
  ALT_RIGHT: "Right Alt",
  RALT: "Right Alt",
  RMENU: "Right Alt",
  RIGHTSHIFT: "Right Shift",
  SHIFTRIGHT: "Right Shift",
  SHIFT_RIGHT: "Right Shift",
  RSHIFT: "Right Shift",
  CAPSLOCK: "Caps Lock",
  CAPS: "Caps Lock",
  CAPS_LOCK: "Caps Lock",
  SPACE: "Space",
  ESCAPE: "Esc",
  ESC: "Esc",
};

const DISPLAY_MACOS_FR: Record<string, string> = {
  CTRL: "⌃",
  CONTROL: "⌃",
  SHIFT: "⇧",
  ALT: "⌥",
  OPTION: "⌥",
  CMD: "⌘",
  COMMAND: "⌘",
  WIN: "⌘",
  WINDOWS: "⌘",
  SUPER: "⌘",
  META: "⌘",
  CMDORCTRL: "⌘",
  COMMANDORCONTROL: "⌘",
  COMMANDORCTRL: "⌘",
  CMDORCONTROL: "⌘",
  RIGHTCTRL: "⌃ droit",
  RIGHTCONTROL: "⌃ droit",
  CONTROLRIGHT: "⌃ droit",
  CONTROL_RIGHT: "⌃ droit",
  RCTRL: "⌃ droit",
  RCONTROL: "⌃ droit",
  RIGHTALT: "⌥ droit",
  ALTRIGHT: "⌥ droit",
  ALT_RIGHT: "⌥ droit",
  RALT: "⌥ droit",
  RMENU: "⌥ droit",
  RIGHTOPTION: "⌥ droit",
  OPTIONRIGHT: "⌥ droit",
  OPTION_RIGHT: "⌥ droit",
  ROPTION: "⌥ droit",
  ROPT: "⌥ droit",
  RIGHTCMD: "⌘ droit",
  CMDRIGHT: "⌘ droit",
  CMD_RIGHT: "⌘ droit",
  RCMD: "⌘ droit",
  RIGHTCOMMAND: "⌘ droit",
  COMMANDRIGHT: "⌘ droit",
  COMMAND_RIGHT: "⌘ droit",
  RCOMMAND: "⌘ droit",
  RIGHTMETA: "⌘ droit",
  METARIGHT: "⌘ droit",
  META_RIGHT: "⌘ droit",
  RMETA: "⌘ droit",
  RIGHTSUPER: "⌘ droit",
  SUPERRIGHT: "⌘ droit",
  RSUPER: "⌘ droit",
  RIGHTSHIFT: "⇧ droit",
  SHIFTRIGHT: "⇧ droit",
  SHIFT_RIGHT: "⇧ droit",
  RSHIFT: "⇧ droit",
  CAPSLOCK: "Verr Maj",
  CAPS: "Verr Maj",
  CAPS_LOCK: "Verr Maj",
  SPACE: "Espace",
  ESCAPE: "Échap",
  ESC: "Échap",
};

const DISPLAY_MACOS_EN: Record<string, string> = {
  ...DISPLAY_MACOS_FR,
  RIGHTCTRL: "Right ⌃",
  RIGHTCONTROL: "Right ⌃",
  CONTROLRIGHT: "Right ⌃",
  CONTROL_RIGHT: "Right ⌃",
  RCTRL: "Right ⌃",
  RCONTROL: "Right ⌃",
  RIGHTALT: "Right ⌥",
  ALTRIGHT: "Right ⌥",
  ALT_RIGHT: "Right ⌥",
  RALT: "Right ⌥",
  RMENU: "Right ⌥",
  RIGHTOPTION: "Right ⌥",
  OPTIONRIGHT: "Right ⌥",
  OPTION_RIGHT: "Right ⌥",
  ROPTION: "Right ⌥",
  ROPT: "Right ⌥",
  RIGHTCMD: "Right ⌘",
  CMDRIGHT: "Right ⌘",
  CMD_RIGHT: "Right ⌘",
  RCMD: "Right ⌘",
  RIGHTCOMMAND: "Right ⌘",
  COMMANDRIGHT: "Right ⌘",
  COMMAND_RIGHT: "Right ⌘",
  RCOMMAND: "Right ⌘",
  RIGHTMETA: "Right ⌘",
  METARIGHT: "Right ⌘",
  META_RIGHT: "Right ⌘",
  RMETA: "Right ⌘",
  RIGHTSUPER: "Right ⌘",
  SUPERRIGHT: "Right ⌘",
  RSUPER: "Right ⌘",
  RIGHTSHIFT: "Right ⇧",
  SHIFTRIGHT: "Right ⇧",
  SHIFT_RIGHT: "Right ⇧",
  RSHIFT: "Right ⇧",
  CAPSLOCK: "Caps Lock",
  CAPS: "Caps Lock",
  CAPS_LOCK: "Caps Lock",
  SPACE: "Space",
  ESCAPE: "Esc",
  ESC: "Esc",
};

/** Keys of an accelerator in localized display form (e.g. ["Ctrl", "Maj", "F2"], ["Ctrl", "Super"] on Linux, or ["⌃", "⌘"] on macOS). */
export function shortcutKeys(accelerator: string, locale: Locale = "fr", os: PlatformOs = "windows"): string[] {
  const table =
    os === "macos"
      ? locale === "en"
        ? DISPLAY_MACOS_EN
        : DISPLAY_MACOS_FR
      : locale === "en"
        ? DISPLAY_EN
        : DISPLAY_FR;
  return accelerator
    .split("+")
    .map((part) => part.trim())
    .filter(Boolean)
    .map((part) => {
      const upper = part.toUpperCase();
      if (os === "linux" && (upper === "WIN" || upper === "WINDOWS" || upper === "SUPER" || upper === "META")) {
        return "Super";
      }
      if (table[upper]) return table[upper];
      const keyLetter = /^KEY([A-Z])$/.exec(upper);
      if (keyLetter) return keyLetter[1];
      const digit = /^DIGIT([0-9])$/.exec(upper);
      if (digit) return digit[1];
      return part.length === 1 ? part.toUpperCase() : part;
    });
}

/** "Ctrl+Shift+F2" -> "Ctrl+Maj+F2" (fr) or "Ctrl+Shift+F2" (en); "Ctrl+Win" -> "Ctrl+Super" on Linux; "Ctrl+Cmd" -> "⌃+⌘" on macOS. */
export function formatShortcut(accelerator: string, locale: Locale = "fr", os: PlatformOs = "windows"): string {
  return shortcutKeys(accelerator, locale, os).join("+");
}

/** Same combination, whatever the spelling ("Control+shift+f2" == "Ctrl+Shift+F2"). */
export function sameShortcut(a: string, b: string, os: PlatformOs = "windows"): boolean {
  const norm = (s: string) => [...shortcutKeys(s, "en", os)].map((k) => k.toUpperCase()).sort().join("+");
  return norm(a) === norm(b);
}

/** Does this keyboard event match the accelerator? (Used by the dev preview only.) */
export function matchesShortcut(accelerator: string, input: KeyInput, os: PlatformOs = "windows"): boolean {
  const right = rightModifierToken(input.code, os);
  if (right && sameShortcut(right, accelerator, os)) {
    if (right === "RightAlt" || right === "RightOption") return !input.shiftKey && !input.metaKey;
    if (right === "RightCtrl") return !input.altKey && !input.shiftKey && !input.metaKey;
    if (right === "RightShift") return !input.ctrlKey && !input.altKey && !input.metaKey;
    if (right === "RightCmd") return !input.ctrlKey && !input.altKey && !input.shiftKey;
  }
  const result = captureShortcut(input, os);
  return result.status === "ok" && sameShortcut(result.accelerator, accelerator, os);
}
