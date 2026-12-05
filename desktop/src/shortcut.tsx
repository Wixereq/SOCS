import { useEffect, useState } from "react";

const named: Record<string, string> = {
  Space: "Space", PageUp: "PageUp", PageDown: "PageDown", End: "End", Home: "Home", Insert: "Insert", Delete: "Delete",
  ArrowLeft: "Left", ArrowUp: "Up", ArrowRight: "Right", ArrowDown: "Down",
  PrintScreen: "PrintScreen", Pause: "Pause", ScrollLock: "ScrollLock",
};

/** Key name the engine's shortcut parser accepts, from the physical key so keyboard layout does not matter. */
function keyName(code: string): string | null {
  const match = /^(?:Key([A-Z])|Digit(\d)|Numpad(\d)|(F(?:[1-9]|1\d|2[0-4])))$/.exec(code);
  if (match) return match[1] ?? match[2] ?? (match[3] !== undefined ? `Num${match[3]}` : match[4]);
  return named[code] ?? null;
}

/** Button that records the next key combination as shortcut text such as `Ctrl+Shift+F10`. */
export function ShortcutRecorder({ disabled, record }: { disabled: boolean; record: (shortcut: string) => Promise<void> }) {
  const [listening, setListening] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!listening) return;
    function keyDown(event: KeyboardEvent) {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape" && !event.ctrlKey && !event.altKey && !event.shiftKey) { setListening(false); return; }
      const key = keyName(event.code);
      if (!key) return; // Modifier on its own, or a key the shortcut cannot use: keep listening.
      const shortcut = [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift", key].filter(Boolean).join("+");
      setListening(false);
      setSaving(true);
      void record(shortcut).finally(() => setSaving(false));
    }
    function cancel() { setListening(false); }
    window.addEventListener("keydown", keyDown, true);
    window.addEventListener("blur", cancel);
    return () => { window.removeEventListener("keydown", keyDown, true); window.removeEventListener("blur", cancel); };
  }, [listening, record]);

  return <button type="button" className={`${listening ? "tonal active" : "outlined"} shortcut-settings`}
    disabled={disabled || saving} aria-live="polite" onClick={() => setListening(!listening)}>
    {listening ? "Press a shortcut… (Esc cancels)" : "Change"}
  </button>;
}
