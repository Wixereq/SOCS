import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";

type Hsv = { h: number; s: number; v: number };

const presets = ["#b3a5ff", "#6750a4", "#0061a4", "#006a6a", "#386a20", "#8b5000", "#b3261e", "#7d5260"];

const clamp = (value: number, min = 0, max = 1) => Math.min(max, Math.max(min, value));

function hexToHsv(hex: string): Hsv | null {
  const match = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!match) return null;
  const n = parseInt(match[1], 16);
  const [r, g, b] = [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((c) => c / 255);
  const max = Math.max(r, g, b), d = max - Math.min(r, g, b);
  const h = d === 0 ? 0 : max === r ? ((g - b) / d + 6) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return { h: h * 60, s: max === 0 ? 0 : d / max, v: max };
}

function hsvToHex({ h, s, v }: Hsv): string {
  const f = (n: number) => {
    const k = (n + h / 60) % 6;
    return Math.round(255 * (v - v * s * clamp(Math.min(k, 4 - k), 0, 1)));
  };
  return `#${[f(5), f(3), f(1)].map((c) => c.toString(16).padStart(2, "0")).join("")}`;
}

/** Seed color field with a Material 3 popover picker. */
export function ColorPicker({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [above, setAbove] = useState(false);
  const [hsv, setHsv] = useState<Hsv>(() => hexToHsv(value) ?? { h: 0, s: 0, v: 0 });
  const [text, setText] = useState(value);
  const hex = hsvToHex(hsv);

  // Follow outside changes without losing hue when saturation or brightness is zero.
  useEffect(() => {
    if (value.toLowerCase() !== hex) {
      const next = hexToHsv(value);
      if (next) setHsv(next);
    }
    setText(value);
  }, [value]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!open) return;
    function outside(event: globalThis.PointerEvent) {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    }
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open]);

  useLayoutEffect(() => {
    if (!open || !root.current) return;
    const box = root.current.getBoundingClientRect();
    const height = popover.current?.offsetHeight ?? 0;
    setAbove(window.innerHeight - box.bottom < height + 8 && box.top > window.innerHeight - box.bottom);
    popover.current?.querySelector<HTMLElement>(".color-area")?.focus();
  }, [open]);

  function commit(next: Hsv) {
    setHsv(next);
    const nextHex = hsvToHex(next);
    setText(nextHex);
    if (nextHex !== value.toLowerCase()) onChange(nextHex);
  }
  function close() {
    setOpen(false);
    field.current?.focus();
  }
  function drag(event: PointerEvent<HTMLDivElement>, apply: (x: number, y: number) => void) {
    if (event.type === "pointerdown") event.currentTarget.setPointerCapture(event.pointerId);
    else if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
    const box = event.currentTarget.getBoundingClientRect();
    apply(clamp((event.clientX - box.left) / box.width), clamp((event.clientY - box.top) / box.height));
  }
  function keys(event: KeyboardEvent<HTMLDivElement>, axes: Record<string, () => Hsv>) {
    const change = axes[event.key];
    if (!change) return;
    event.preventDefault();
    commit(change());
  }
  const step = (event: KeyboardEvent) => (event.shiftKey ? 10 : 1);

  return <div className="field">
    <span id={`${id}-label`} onClick={() => field.current?.focus()}>{label}</span>
    <div ref={root} className={`color-picker${open ? " open" : ""}`}
      onKeyDown={(event) => { if (event.key === "Escape" && open) { event.preventDefault(); close(); } }}>
      <button ref={field} type="button" className="m3-select-field" aria-haspopup="dialog" aria-expanded={open}
        aria-controls={`${id}-popover`} aria-labelledby={`${id}-label ${id}-value`} onClick={() => setOpen(!open)}>
        <span className="color-swatch" style={{ background: value }} aria-hidden="true" />
        <span className="m3-select-value" id={`${id}-value`}>{value.toUpperCase()}</span>
        <span className="m3-select-arrow" aria-hidden="true" />
      </button>
      {open && <div ref={popover} id={`${id}-popover`} role="dialog" aria-labelledby={`${id}-label`}
        className={`color-popover${above ? " above" : ""}`}>
        <div className="color-area" role="slider" tabIndex={0} aria-label="Saturation and brightness"
          aria-valuetext={`Saturation ${Math.round(hsv.s * 100)}%, brightness ${Math.round(hsv.v * 100)}%`}
          aria-valuenow={Math.round(hsv.s * 100)} aria-valuemin={0} aria-valuemax={100}
          style={{ background: `linear-gradient(to top, #000, transparent), linear-gradient(to right, #fff, hsl(${hsv.h} 100% 50%))` }}
          onPointerDown={(event) => drag(event, (x, y) => commit({ ...hsv, s: x, v: 1 - y }))}
          onPointerMove={(event) => drag(event, (x, y) => commit({ ...hsv, s: x, v: 1 - y }))}
          onKeyDown={(event) => keys(event, {
            ArrowLeft: () => ({ ...hsv, s: clamp(hsv.s - step(event) / 100) }),
            ArrowRight: () => ({ ...hsv, s: clamp(hsv.s + step(event) / 100) }),
            ArrowUp: () => ({ ...hsv, v: clamp(hsv.v + step(event) / 100) }),
            ArrowDown: () => ({ ...hsv, v: clamp(hsv.v - step(event) / 100) }),
          })}>
          <span className="color-thumb" style={{ left: `${hsv.s * 100}%`, top: `${(1 - hsv.v) * 100}%`, background: hex }} />
        </div>
        <div className="hue-track" role="slider" tabIndex={0} aria-label="Hue"
          aria-valuenow={Math.round(hsv.h)} aria-valuemin={0} aria-valuemax={360}
          onPointerDown={(event) => drag(event, (x) => commit({ ...hsv, h: x * 360 }))}
          onPointerMove={(event) => drag(event, (x) => commit({ ...hsv, h: x * 360 }))}
          onKeyDown={(event) => keys(event, {
            ArrowLeft: () => ({ ...hsv, h: clamp(hsv.h - step(event), 0, 360) }),
            ArrowDown: () => ({ ...hsv, h: clamp(hsv.h - step(event), 0, 360) }),
            ArrowRight: () => ({ ...hsv, h: clamp(hsv.h + step(event), 0, 360) }),
            ArrowUp: () => ({ ...hsv, h: clamp(hsv.h + step(event), 0, 360) }),
          })}>
          <span className="color-thumb" style={{ left: `${hsv.h / 3.6}%`, background: `hsl(${hsv.h} 100% 50%)` }} />
        </div>
        <div className="color-presets" role="group" aria-label="Preset colors">
          {presets.map((preset) => <button key={preset} type="button" className="color-preset" aria-label={preset.toUpperCase()}
            aria-pressed={preset === value.toLowerCase()} style={{ background: preset }}
            onClick={() => commit(hexToHsv(preset)!)} />)}
        </div>
        <label className="color-hex">Hex
          <input value={text} spellCheck={false} maxLength={7} aria-invalid={!hexToHsv(text)}
            onChange={(event) => {
              setText(event.currentTarget.value);
              const next = hexToHsv(event.currentTarget.value);
              if (next) commit(next);
            }}
            onBlur={() => setText(value)}
            onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); close(); } }} />
        </label>
      </div>}
    </div>
  </div>;
}
