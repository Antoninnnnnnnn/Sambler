import { describe, expect, it } from "vitest";
import {
  captureShortcut,
  formatShortcut,
  matchesShortcut,
  rightModifierToken,
  sameShortcut,
  shortcutKeys,
  type KeyInput,
} from "./shortcut";

const key = (k: string, code: string, mods: Partial<KeyInput> = {}): KeyInput => ({
  key: k,
  code,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  metaKey: false,
  ...mods,
});

describe("captureShortcut", () => {
  it("produces accelerator syntax for Ctrl+Win and 2- or 3-key combos", () => {
    expect(captureShortcut(key("Meta", "MetaLeft", { ctrlKey: true, metaKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Win",
    });
    expect(captureShortcut(key("Control", "ControlLeft", { ctrlKey: true, metaKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Win",
    });
    expect(captureShortcut(key("Super", "MetaLeft", { ctrlKey: true, metaKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Win",
    });
    expect(captureShortcut(key("Super", "MetaLeft", { ctrlKey: true, metaKey: true }), "linux")).toEqual({
      status: "ok",
      accelerator: "Ctrl+Super",
    });
    expect(captureShortcut(key("Meta", "MetaLeft", { metaKey: true }), "linux")).toEqual({
      status: "pending",
      modifiers: ["Super"],
    });
    expect(captureShortcut(key(" ", "Space", { altKey: true }))).toEqual({
      status: "ok",
      accelerator: "Alt+Space",
    });
    expect(captureShortcut(key(" ", "Space", { ctrlKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Space",
    });
    expect(captureShortcut(key("F2", "F2", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Shift+F2",
    });
    expect(captureShortcut(key("D", "KeyD", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Shift+D",
    });
    expect(captureShortcut(key(" ", "Space", { altKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Alt+Shift+Space",
    });
  });

  it("keeps listening while only modifiers are held", () => {
    expect(captureShortcut(key("Control", "ControlLeft", { ctrlKey: true }))).toEqual({
      status: "pending",
      modifiers: ["Ctrl"],
    });
    expect(captureShortcut(key("Meta", "MetaLeft", { metaKey: true }))).toEqual({
      status: "pending",
      modifiers: ["Win"],
    });
    expect(captureShortcut(key("Shift", "ShiftLeft", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "pending",
      modifiers: ["Ctrl", "Shift"],
    });
  });

  it("recognizes right-hand modifiers as single-key candidates while allowing combos", () => {
    expect(captureShortcut(key("Control", "ControlRight", { ctrlKey: true }))).toEqual({
      status: "pending",
      modifiers: ["RightCtrl"],
    });
    expect(captureShortcut(key("Alt", "AltRight", { altKey: true }))).toEqual({
      status: "pending",
      modifiers: ["RightAlt"],
    });
    // French AZERTY Windows reports Right Alt as AltGraph with ctrlKey+altKey.
    expect(captureShortcut(key("AltGraph", "AltRight", { ctrlKey: true, altKey: true, altGraph: true }))).toEqual({
      status: "pending",
      modifiers: ["RightAlt"],
    });
    expect(captureShortcut(key("Shift", "ShiftRight", { shiftKey: true }))).toEqual({
      status: "pending",
      modifiers: ["RightShift"],
    });
    expect(rightModifierToken("ControlRight")).toBe("RightCtrl");
    expect(rightModifierToken("AltRight")).toBe("RightAlt");
    expect(rightModifierToken("ShiftRight")).toBe("RightShift");
    expect(rightModifierToken("ControlLeft")).toBeNull();

    // Holding ControlRight with Shift and F2 still captures the combo normally.
    expect(captureShortcut(key("F2", "F2", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Shift+F2",
    });
  });

  it("accepts CapsLock and F13 to F24 alone", () => {
    expect(captureShortcut(key("CapsLock", "CapsLock"))).toEqual({ status: "ok", accelerator: "CapsLock" });
    expect(captureShortcut(key("CapsLock", "CapsLock", { ctrlKey: true }))).toEqual({
      status: "rejected",
      reason: "unsupported-key",
    });
    expect(captureShortcut(key("F13", "F13"))).toEqual({ status: "ok", accelerator: "F13" });
    expect(captureShortcut(key("F24", "F24"))).toEqual({ status: "ok", accelerator: "F24" });
  });

  it.each([
    ["Win+D", key("d", "KeyD", { metaKey: true }), "windows-key"],
    ["Win+Shift+D", key("d", "KeyD", { metaKey: true, shiftKey: true }), "windows-key"],
    ["Ctrl+Win+D", key("d", "KeyD", { ctrlKey: true, metaKey: true }), "windows-key"],
    ["Alt+Win", key("Meta", "MetaLeft", { altKey: true, metaKey: true }), "windows-key"],
    ["F12", key("F12", "F12", { ctrlKey: true }), "f12"],
    ["Ctrl+Alt", key("k", "KeyK", { ctrlKey: true, altKey: true }), "ctrl-alt"],
    ["Ctrl+AltRight (non-AltGraph)", key("Alt", "AltRight", { ctrlKey: true, altKey: true }), "ctrl-alt"],
    ["AltGr", key("€", "KeyE", { altGraph: true }), "ctrl-alt"],
    ["bare F2", key("F2", "F2"), "needs-modifier"],
    ["bare letter", key("a", "KeyA"), "needs-modifier"],
    ["Shift+Space", key(" ", "Space", { shiftKey: true }), "needs-two-modifiers"],
    ["Ctrl+letter", key("c", "KeyC", { ctrlKey: true }), "needs-two-modifiers"],
    ["Shift+letter", key("A", "KeyA", { shiftKey: true }), "needs-two-modifiers"],
    ["Alt+F4", key("F4", "F4", { altKey: true }), "reserved"],
    ["Enter", key("Enter", "Enter", { ctrlKey: true, shiftKey: true }), "unsupported-key"],
    ["punctuation", key(",", "KeyM", { ctrlKey: true, shiftKey: true }), "unsupported-key"],
  ])("rejects %s", (_label, input, reason) => {
    expect(captureShortcut(input)).toEqual({ status: "rejected", reason });
  });

  it("follows the printed letter on AZERTY and the physical key for digits", () => {
    // AZERTY: the key printed "A" sits where QWERTY has Q.
    expect(captureShortcut(key("A", "KeyQ", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Shift+A",
    });
    // AZERTY digit row produces "&" without Shift: the virtual key is still 1.
    expect(captureShortcut(key("&", "Digit1", { ctrlKey: true, shiftKey: true }))).toEqual({
      status: "ok",
      accelerator: "Ctrl+Shift+1",
    });
  });
});

describe("display", () => {
  it("formats combos and single-key shortcuts in French", () => {
    expect(formatShortcut("Ctrl+Win")).toBe("Ctrl+Win");
    expect(shortcutKeys("Ctrl+Super")).toEqual(["Ctrl", "Win"]);
    expect(formatShortcut("Ctrl+Win", "fr", "linux")).toBe("Ctrl+Super");
    expect(shortcutKeys("Ctrl+Super", "en", "linux")).toEqual(["Ctrl", "Super"]);
    expect(formatShortcut("Alt+Space")).toBe("Alt+Espace");
    expect(formatShortcut("Ctrl+Shift+F2")).toBe("Ctrl+Maj+F2");
    expect(shortcutKeys("Alt+Shift+Space")).toEqual(["Alt", "Maj", "Espace"]);
    expect(shortcutKeys("CommandOrControl+Shift+KeyD")).toEqual(["Ctrl", "Maj", "D"]);
    expect(formatShortcut("RightCtrl")).toBe("Ctrl Droit");
    expect(formatShortcut("RCTRL")).toBe("Ctrl Droit");
    expect(formatShortcut("RCONTROL")).toBe("Ctrl Droit");
    expect(formatShortcut("RightAlt")).toBe("Alt Droit");
    expect(formatShortcut("RALT")).toBe("Alt Droit");
    expect(formatShortcut("RMENU")).toBe("Alt Droit");
    expect(formatShortcut("RightShift")).toBe("Maj Droit");
    expect(formatShortcut("RSHIFT")).toBe("Maj Droit");
    expect(formatShortcut("CapsLock")).toBe("Verr Maj");
    expect(formatShortcut("CAPS")).toBe("Verr Maj");
    expect(formatShortcut("CAPS_LOCK")).toBe("Verr Maj");
    expect(formatShortcut("F13")).toBe("F13");
    expect(formatShortcut("F24")).toBe("F24");
    // CMD/COMMAND are not aliased to Win (Windows policy parity with Rust).
    expect(formatShortcut("Ctrl+Cmd")).not.toBe("Ctrl+Win");
    expect(formatShortcut("Ctrl+Command")).not.toBe("Ctrl+Win");
  });

  it("compares spellings", () => {
    expect(sameShortcut("control+super", "Ctrl+Win")).toBe(true);
    expect(sameShortcut("Win+Ctrl", "Ctrl+Win")).toBe(true);
    expect(sameShortcut("control+shift+f2", "Ctrl+Shift+F2")).toBe(true);
    expect(sameShortcut("Ctrl+Shift+F3", "Ctrl+Shift+F2")).toBe(false);
    expect(sameShortcut("rightctrl", "RightCtrl")).toBe(true);
    expect(sameShortcut("RControl", "RightCtrl")).toBe(true);
    expect(sameShortcut("RMENU", "RightAlt")).toBe(true);
    expect(sameShortcut("RShift", "RightShift")).toBe(true);
    expect(sameShortcut("CAPS_LOCK", "CapsLock")).toBe(true);
    expect(sameShortcut("RightCtrl", "Ctrl")).toBe(false);
    expect(sameShortcut("Ctrl+Cmd", "Ctrl+Win")).toBe(false);
  });

  it("matches single-key shortcuts in matchesShortcut", () => {
    expect(matchesShortcut("RightCtrl", key("Control", "ControlRight", { ctrlKey: true }))).toBe(true);
    expect(matchesShortcut("RightCtrl", key("Control", "ControlLeft", { ctrlKey: true }))).toBe(false);
    expect(matchesShortcut("RightAlt", key("AltGraph", "AltRight", { ctrlKey: true, altKey: true, altGraph: true }))).toBe(true);
    expect(matchesShortcut("RightShift", key("Shift", "ShiftRight", { shiftKey: true }))).toBe(true);
    expect(matchesShortcut("CapsLock", key("CapsLock", "CapsLock"))).toBe(true);
    expect(matchesShortcut("F18", key("F18", "F18"))).toBe(true);
  });

  it("captures, formats, compares and matches macOS shortcuts cleanly in FR and EN", () => {
    expect(captureShortcut(key("Meta", "MetaLeft", { ctrlKey: true, metaKey: true }), "macos")).toEqual({
      status: "ok",
      accelerator: "Ctrl+Cmd",
    });
    expect(captureShortcut(key("Control", "ControlLeft", { ctrlKey: true, metaKey: true }), "macos")).toEqual({
      status: "ok",
      accelerator: "Ctrl+Cmd",
    });
    expect(captureShortcut(key("Meta", "MetaRight", { metaKey: true }), "macos")).toEqual({
      status: "pending",
      modifiers: ["RightCmd"],
    });
    expect(captureShortcut(key("Meta", "MetaLeft", { metaKey: true }), "macos")).toEqual({
      status: "pending",
      modifiers: ["Cmd"],
    });
    expect(captureShortcut(key("Alt", "AltRight", { altKey: true }), "macos")).toEqual({
      status: "pending",
      modifiers: ["RightOption"],
    });
    expect(captureShortcut(key("d", "KeyD", { metaKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "windows-key",
    });
    expect(captureShortcut(key("F20", "F20"), "macos")).toEqual({ status: "ok", accelerator: "F20" });
    expect(captureShortcut(key("F21", "F21"), "macos")).toEqual({
      status: "rejected",
      reason: "unsupported-key",
    });

    expect(rightModifierToken("AltRight", "macos")).toBe("RightOption");
    expect(rightModifierToken("MetaRight", "macos")).toBe("RightCmd");
    expect(rightModifierToken("MetaLeft", "macos")).toBeNull();

    expect(formatShortcut("Ctrl+Cmd", "fr", "macos")).toBe("⌃+⌘");
    expect(formatShortcut("Ctrl+Cmd", "en", "macos")).toBe("⌃+⌘");
    expect(formatShortcut("RightOption", "fr", "macos")).toBe("⌥ droit");
    expect(formatShortcut("RightOption", "en", "macos")).toBe("Right ⌥");
    expect(formatShortcut("RightCmd", "fr", "macos")).toBe("⌘ droit");
    expect(formatShortcut("RightCmd", "en", "macos")).toBe("Right ⌘");
    expect(formatShortcut("Alt+Space", "fr", "macos")).toBe("⌥+Espace");
    expect(formatShortcut("Alt+Space", "en", "macos")).toBe("⌥+Space");
    expect(formatShortcut("RightCtrl", "fr", "macos")).toBe("⌃ droit");
    expect(formatShortcut("RightCtrl", "en", "macos")).toBe("Right ⌃");
    expect(formatShortcut("CapsLock", "fr", "macos")).toBe("Verr Maj");
    expect(formatShortcut("CapsLock", "en", "macos")).toBe("Caps Lock");

    expect(sameShortcut("Ctrl+Cmd", "Cmd+Ctrl", "macos")).toBe(true);
    expect(sameShortcut("RightOption", "RightAlt", "macos")).toBe(true);
    expect(sameShortcut("RightCmd", "RightCommand", "macos")).toBe(true);

    expect(matchesShortcut("RightOption", key("Alt", "AltRight", { altKey: true }), "macos")).toBe(true);
    expect(matchesShortcut("RightCmd", key("Meta", "MetaRight", { metaKey: true }), "macos")).toBe(true);
    expect(matchesShortcut("Ctrl+Cmd", key("Meta", "MetaLeft", { ctrlKey: true, metaKey: true }), "macos")).toBe(true);
  });

  it("rejects macOS Option-composed letters and Dead keys instead of falling back to QWERTY codes", () => {
    // AZERTY macOS ⌥+⇧+A emits key: "Æ", code: "KeyQ" — must NOT bind Alt+Shift+Q.
    expect(captureShortcut(key("Æ", "KeyQ", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    // macOS ⌥+⇧+P emits key: "∏", code: "KeyP".
    expect(captureShortcut(key("∏", "KeyP", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    // macOS Option dead keys (e.g. ⌥+E, ⌥+N, ⌥+⇧+E) emit key: "Dead".
    expect(captureShortcut(key("Dead", "KeyE", { altKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    expect(captureShortcut(key("Dead", "KeyN", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    // AZERTY macOS ⌥+M / ⌥+⇧+M sits on physical Semicolon ("µ", "Ó", or "Dead").
    expect(captureShortcut(key("Ó", "Semicolon", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    expect(captureShortcut(key("µ", "Semicolon", { altKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    expect(captureShortcut(key("Dead", "Semicolon", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "macos-option-letter",
    });
    // Non-letter punctuation on Semicolon (e.g. QWERTY ⌥+; -> "…") stays unsupported-key.
    expect(captureShortcut(key("…", "Semicolon", { altKey: true }), "macos")).toEqual({
      status: "rejected",
      reason: "unsupported-key",
    });
    // Non-letter Option shortcuts on macOS still work normally.
    expect(captureShortcut(key(" ", "Space", { altKey: true }), "macos")).toEqual({
      status: "ok",
      accelerator: "Alt+Space",
    });
    expect(captureShortcut(key("F2", "F2", { altKey: true }), "macos")).toEqual({
      status: "ok",
      accelerator: "Alt+F2",
    });
    expect(captureShortcut(key("¡", "Digit1", { altKey: true, shiftKey: true }), "macos")).toEqual({
      status: "ok",
      accelerator: "Alt+Shift+1",
    });
  });
});
