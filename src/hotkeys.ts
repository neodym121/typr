// Settings → Hotkeys: the dictation hotkey and the quick ask hotkey (the
// recording mode next to them stays in main.ts); the setup's last step
// records the dictation hotkey too. A hotkey is recorded by
// pressing it: 2 or 3 keys, or the middle or a side mouse button. The
// dictation hotkey may also be one modifier alone, such as Alt (or two or
// three, like Ctrl+Alt), and the quick ask one may be modifiers alone too,
// which fire when they are let go (modifier_hotkey.rs); the plugin behind
// the other hotkeys needs a key besides them. While a hotkey is recorded,
// Typr's own are paused: Windows would swallow a registered combination
// before the page saw it.

import { invoke } from "@tauri-apps/api/core";
import { formatHotkey, formatKey, t, type MessageKey } from "./i18n";

export interface HotkeysHost {
  settings: () => {
    hotkey: string;
    askHotkey: string;
    selectEditHotkey: string;
    quickAsk: { enabled: boolean };
    selectEdit: { enabled: boolean };
  };
  save: () => Promise<void>;
}

/** Mouse buttons that can be the whole hotkey, by MouseEvent.button (mouse.rs) */
const MOUSE_HOTKEYS: Record<number, string> = { 1: "MouseMiddle", 3: "MouseBack", 4: "MouseForward" };
const MODIFIERS = ["Ctrl", "Alt", "Shift", "Super"];
/** Modifiers that may be a hotkey on their own; the Windows key belongs to the system */
const ALONE_MODIFIERS = ["Ctrl", "Alt", "Shift"];

interface Recorder {
  button: HTMLElement;
  text: HTMLElement;
  hint: HTMLElement;
  /** The hint while not recording */
  idleHint: () => MessageKey;
  prompt: MessageKey;
  promptHint: MessageKey;
  get: () => string;
  set: (hotkey: string) => void;
  modifiersAlone: boolean;
  /** One modifier alone is a hotkey too (the dictation one) */
  singleModifier: boolean;
  /** The other hotkeys, which this one can't copy */
  others: () => string[];
  taken: MessageKey;
}

let host: HotkeysHost | undefined;
let recorders: Recorder[] = [];
/** The recorder listening for keys, if any */
let active: Recorder | null = null;

function render(recorder: Recorder) {
  if (active === recorder) return;
  recorder.text.textContent = formatHotkey(recorder.get());
  recorder.hint.textContent = t(recorder.idleHint());
}

function keyIdentifier(e: KeyboardEvent): string {
  if (e.key === "Control") return "Ctrl";
  if (e.key === "Shift") return "Shift";
  if (e.key === "Alt") return "Alt";
  if (e.key === "Meta") return "Super";
  if (e.code === "Space") return "Space";
  if (e.code) return e.code;
  return e.key;
}

/** Modifiers first, in a fixed order, then the keys */
function sortKeys(keys: Set<string>): string {
  return Array.from(keys)
    .sort((a, b) => {
      const aMod = MODIFIERS.indexOf(a);
      const bMod = MODIFIERS.indexOf(b);
      if (aMod !== -1 && bMod !== -1) return aMod - bMod;
      if (aMod !== -1) return -1;
      if (bMod !== -1) return 1;
      return a.localeCompare(b);
    })
    .join("+");
}

function pauseHotkeys(paused: boolean) {
  invoke("pause_hotkeys", { paused }).catch((err) => console.error("Failed to pause the hotkeys:", err));
}

function record(recorder: Recorder) {
  if (active) return;
  active = recorder;
  pauseHotkeys(true);
  const { button, text, hint } = recorder;

  const pressedKeys = new Set<string>();
  const strokeKeys = new Set<string>();
  let messageTimer: number | undefined;

  button.classList.add("recording");
  text.textContent = t(recorder.prompt);
  hint.textContent = t(recorder.promptHint);

  /** Says why that didn't work, then asks again */
  const complain = (message: string) => {
    text.textContent = message;
    window.clearTimeout(messageTimer);
    messageTimer = window.setTimeout(() => {
      if (active === recorder && strokeKeys.size === 0) text.textContent = t(recorder.prompt);
    }, 1200);
  };

  /** Why `hotkey` can't be this one, if it can't */
  const problem = (hotkey: string): string | null => {
    if (!recorder.modifiersAlone && hotkey.split("+").every((key) => MODIFIERS.includes(key))) {
      return t("hotkeys.needKey");
    }
    if (recorder.others().some((other) => hotkey.toLowerCase() === other.toLowerCase())) return t(recorder.taken);
    return null;
  };

  const onKeyDown = (e: KeyboardEvent) => {
    e.preventDefault();
    e.stopPropagation();

    if (e.key === "Escape" && pressedKeys.size === 0) {
      cleanup();
      return;
    }

    const keyName = keyIdentifier(e);
    if (!keyName) return;
    if (pressedKeys.size >= 3 && !pressedKeys.has(keyName)) {
      return; // maximum 3 keys
    }

    pressedKeys.add(keyName);
    strokeKeys.add(keyName);
    window.clearTimeout(messageTimer);
    const shown = Array.from(strokeKeys).map(formatKey);
    text.textContent = shown.join("+") + (strokeKeys.size < 2 ? " + ..." : "");
  };

  // Saves the recorded hotkey; a failed save brings the previous one back
  const saveHotkey = (hotkey: string) => {
    const previous = recorder.get();
    recorder.set(hotkey);
    text.textContent = formatHotkey(hotkey);
    removeListeners();
    host!
      .save()
      .then(() => cleanup())
      .catch(() => {
        recorder.set(previous);
        text.textContent = t("recording.saveError");
        window.setTimeout(() => cleanup(), 1200);
      });
  };

  const onKeyUp = (e: KeyboardEvent) => {
    e.preventDefault();
    e.stopPropagation();

    const keyName = keyIdentifier(e);
    // One modifier alone is a hotkey where the recorder allows it
    const keys = Array.from(strokeKeys);
    const alone = keys.length === 1 && recorder.singleModifier && ALONE_MODIFIERS.includes(keys[0]);
    if ((strokeKeys.size >= 2 && strokeKeys.size <= 3) || alone) {
      const hotkey = sortKeys(strokeKeys);
      const why = problem(hotkey);
      if (!why) {
        saveHotkey(hotkey);
        return;
      }
      strokeKeys.clear();
      pressedKeys.delete(keyName);
      complain(why);
      return;
    }

    pressedKeys.delete(keyName);
    if (pressedKeys.size === 0 && strokeKeys.size > 0) {
      const loneModifier = keys.length === 1 && MODIFIERS.includes(keys[0]);
      strokeKeys.clear();
      const why: MessageKey = !recorder.singleModifier
        ? "recording.needKeys"
        : loneModifier && keys[0] === "Super"
          ? "recording.winAlone"
          : "recording.needModifier";
      complain(t(why));
    }
  };

  // The middle or a side mouse button becomes the hotkey on its own;
  // any other click outside the button cancels. The button is saved once it
  // is released: the hook that takes it over must not catch this release
  let pressedMouse = -1;
  const onMouseDown = (e: MouseEvent) => {
    if (MOUSE_HOTKEYS[e.button] && pressedKeys.size === 0) {
      e.preventDefault();
      e.stopPropagation();
      pressedMouse = e.button;
      return;
    }
    if (!button.contains(e.target as Node)) {
      cleanup();
    }
  };

  const onMouseUp = (e: MouseEvent) => {
    if (e.button !== pressedMouse) return;
    e.preventDefault();
    e.stopPropagation();
    pressedMouse = -1;
    const hotkey = MOUSE_HOTKEYS[e.button];
    const why = problem(hotkey);
    if (why) complain(why);
    else saveHotkey(hotkey);
  };

  const removeListeners = () => {
    window.removeEventListener("keydown", onKeyDown, true);
    window.removeEventListener("keyup", onKeyUp, true);
    window.removeEventListener("mousedown", onMouseDown, true);
    window.removeEventListener("mouseup", onMouseUp, true);
  };

  const cleanup = () => {
    window.clearTimeout(messageTimer);
    removeListeners();
    pauseHotkeys(false);
    active = null;
    button.classList.remove("recording");
    render(recorder);
  };

  window.addEventListener("keydown", onKeyDown, true);
  window.addEventListener("keyup", onKeyUp, true);
  window.addEventListener("mousedown", onMouseDown, true);
  window.addEventListener("mouseup", onMouseUp, true);
}

// ── Public ───────────────────────────────────────────

export function initHotkeys(appHost: HotkeysHost) {
  host = appHost;
  const settings = () => host!.settings();
  const element = (id: string) => document.getElementById(id)!;

  recorders = [
    dictationRecorder(element("hotkey-btn"), element("hotkey-text"), element("hotkey-hint"), "recording.hotkeyHint"),
    {
      button: element("ask-hotkey-btn"),
      text: element("ask-hotkey-text"),
      hint: element("ask-hotkey-hint"),
      idleHint: () => (settings().quickAsk.enabled ? "hotkeys.askHint" : "hotkeys.askOffHint"),
      prompt: "hotkeys.askPressKeys",
      promptHint: "hotkeys.askPressKeysHint",
      get: () => settings().askHotkey || "Ctrl+Alt",
      set: (hotkey) => (settings().askHotkey = hotkey),
      modifiersAlone: true,
      singleModifier: false,
      others: () => [settings().hotkey, settings().selectEditHotkey || "Ctrl+Shift+E"],
      taken: "hotkeys.takenDictation",
    },
    {
      button: element("se-hotkey-btn"),
      text: element("se-hotkey-text"),
      hint: element("se-hotkey-hint"),
      idleHint: () => (settings().selectEdit.enabled ? "hotkeys.selectHint" : "hotkeys.selectOffHint"),
      prompt: "recording.pressKeys",
      promptHint: "recording.pressKeysHint",
      get: () => settings().selectEditHotkey || "Ctrl+Shift+E",
      set: (hotkey) => (settings().selectEditHotkey = hotkey),
      modifiersAlone: false,
      singleModifier: false,
      others: () => [settings().hotkey, settings().askHotkey || "Ctrl+Alt"],
      taken: "hotkeys.takenSelect",
    },
  ];

  for (const recorder of recorders) {
    recorder.button.addEventListener("click", () => record(recorder));
  }
}

function dictationRecorder(button: HTMLElement, text: HTMLElement, hint: HTMLElement, idleHint: MessageKey): Recorder {
  const settings = () => host!.settings();
  return {
    button,
    text,
    hint,
    idleHint: () => idleHint,
    prompt: "hotkeys.dictationPressKeys",
    promptHint: "hotkeys.dictationPressKeysHint",
    get: () => settings().hotkey,
    set: (hotkey) => (settings().hotkey = hotkey),
    modifiersAlone: true,
    singleModifier: true,
    others: () => [settings().askHotkey || "Ctrl+Alt", settings().selectEditHotkey || "Ctrl+Shift+E"],
    taken: "hotkeys.takenAsk",
  };
}

/** Makes `button` record the dictation hotkey like the one in Settings →
 *  Hotkeys (the setup's last step), showing it in `text`. */
export function bindDictationHotkey(button: HTMLElement, text: HTMLElement, hint: HTMLElement, idleHint: MessageKey) {
  const recorder = dictationRecorder(button, text, hint, idleHint);
  button.addEventListener("click", () => record(recorder));
  render(recorder);
}

/** Shows the saved hotkeys (after the settings load or change). */
export function fillHotkeys() {
  recorders.forEach(render);
}

/** Texts set from code, after a language switch. */
export function translateHotkeys() {
  recorders.forEach(render);
}
