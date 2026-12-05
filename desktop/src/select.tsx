import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";

export type Option = { value: string; label: string };

/** Dropdown styled like the app's text inputs, with a Material 3 menu. */
export function Select({ label, value, options, onChange, disabled = false }: {
  label: string; value: string; options: Option[]; onChange: (value: string) => void; disabled?: boolean;
}) {
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const [above, setAbove] = useState(false);
  const typed = useRef({ text: "", at: 0 });
  const selectedIndex = options.findIndex((option) => option.value === value);
  const selected = options[selectedIndex];

  useEffect(() => {
    if (!open) return;
    function outside(event: PointerEvent) {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    }
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open]);

  useEffect(() => { if (disabled) setOpen(false); }, [disabled]);

  useLayoutEffect(() => {
    if (!open || !root.current) return;
    const field = root.current.getBoundingClientRect();
    const height = Math.min(list.current?.scrollHeight ?? 0, 320);
    setAbove(window.innerHeight - field.bottom < height + 8 && field.top > window.innerHeight - field.bottom);
  }, [open]);

  useEffect(() => {
    if (open) list.current?.children[active]?.scrollIntoView({ block: "nearest" });
  }, [open, active]);

  function show() {
    if (disabled || options.length === 0) return;
    setActive(Math.max(0, selectedIndex));
    setOpen(true);
  }
  function choose(index: number) {
    const option = options[index];
    setOpen(false);
    if (option && option.value !== value) onChange(option.value);
  }
  function keyDown(event: KeyboardEvent<HTMLButtonElement>) {
    if (disabled) return;
    const last = options.length - 1;
    const move = (index: number) => { event.preventDefault(); if (open) setActive(index); else show(); };
    switch (event.key) {
      case "ArrowDown": return move(Math.min(last, active + 1));
      case "ArrowUp": return move(Math.max(0, active - 1));
      case "Home": return move(0);
      case "End": return move(last);
      case "Enter": case " ":
        event.preventDefault();
        return open ? choose(active) : show();
      case "Escape": case "Tab":
        if (open) { if (event.key === "Escape") event.preventDefault(); setOpen(false); }
        return;
    }
    if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const now = performance.now();
      typed.current = { text: (now - typed.current.at > 700 ? "" : typed.current.text) + event.key.toLowerCase(), at: now };
      const start = open ? active : Math.max(0, selectedIndex);
      const order = [...options.keys()].map((n) => (start + 1 + n) % options.length);
      const match = order.find((n) => options[n].label.toLowerCase().startsWith(typed.current.text));
      if (match !== undefined) { if (open) setActive(match); else choose(match); }
    }
  }

  return <div className="field">
    <span id={`${id}-label`} onClick={() => document.getElementById(`${id}-field`)?.focus()}>{label}</span>
    <div ref={root} className={`m3-select${open ? " open" : ""}${disabled ? " disabled" : ""}`}>
    <button type="button" role="combobox" id={`${id}-field`} className="m3-select-field" disabled={disabled}
      aria-haspopup="listbox" aria-expanded={open} aria-controls={`${id}-list`} aria-labelledby={`${id}-label ${id}-field`}
      aria-activedescendant={open ? `${id}-${active}` : undefined}
      onClick={() => open ? setOpen(false) : show()} onKeyDown={keyDown}>
      <span className="m3-select-value">{selected?.label ?? ""}</span>
      <span className="m3-select-arrow" aria-hidden="true" />
    </button>
    {open && <ul ref={list} role="listbox" id={`${id}-list`} aria-labelledby={`${id}-label`} tabIndex={-1}
      className={`m3-menu${above ? " above" : ""}`}>
      {options.map((option, index) =>
        <li key={option.value} id={`${id}-${index}`} role="option" aria-selected={index === selectedIndex}
          className={index === active ? "active" : undefined}
          onPointerMove={() => setActive(index)}
          onPointerDown={(event) => event.preventDefault()}
          onClick={() => choose(index)}>{option.label}</li>)}
    </ul>}
    </div>
  </div>;
}
