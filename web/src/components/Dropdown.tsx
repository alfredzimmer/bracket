import { useEffect, useId, useRef, useState } from 'react';

/*
 * A small listbox in the app's own style, for places a native <select> would look foreign: a labelled segment that
 * opens a card of options. Keyboard: ↑ ↓ Home End to move, Enter or Space to pick, Escape to close.
 */

export interface DropdownOption { value: string; label: string; detail?: string; muted?: boolean }

export function Dropdown({ label, value, options, onChange, className = '', disabled = false, detailInButton = true }: {
  label: string;
  value: string;
  options: DropdownOption[];
  onChange: (v: string) => void;
  className?: string;
  disabled?: boolean;
  /** Show the selected option's detail on the button too, not only in the list. */
  detailInButton?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const id = useId();
  const cur = options.find(o => o.value === value);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setOpen(false); };
    addEventListener('pointerdown', onDown);
    return () => removeEventListener('pointerdown', onDown);
  }, [open]);

  // Keep the highlighted option in view while moving with the keyboard.
  useEffect(() => {
    if (open) list.current?.querySelector<HTMLElement>(`[data-i="${hi}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [open, hi]);

  const show = () => { setHi(Math.max(0, options.findIndex(o => o.value === value))); setOpen(true); };
  const pick = (v: string) => { onChange(v); setOpen(false); btn.current?.focus(); };

  const onKey = (e: React.KeyboardEvent) => {
    if (!open) {
      if (['ArrowDown', 'ArrowUp', 'Enter', ' '].includes(e.key)) { e.preventDefault(); show(); }
      return;
    }
    if (e.key === 'Escape') { e.preventDefault(); setOpen(false); }
    else if (e.key === 'Tab') setOpen(false);
    else if (e.key === 'ArrowDown') { e.preventDefault(); setHi(h => Math.min(h + 1, options.length - 1)); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setHi(h => Math.max(h - 1, 0)); }
    else if (e.key === 'Home') { e.preventDefault(); setHi(0); }
    else if (e.key === 'End') { e.preventDefault(); setHi(options.length - 1); }
    else if ((e.key === 'Enter' || e.key === ' ') && options[hi]) { e.preventDefault(); pick(options[hi].value); }
  };

  return (
    <div className={`seg dd ${className}`} ref={box} onKeyDown={onKey}>
      <span className="seg-k" id={`${id}-k`}>{label}</span>
      <button
        ref={btn} type="button" className={`dd-btn${open ? ' on' : ''}`} disabled={disabled}
        aria-haspopup="listbox" aria-expanded={open} aria-labelledby={`${id}-k ${id}-v`} aria-controls={open ? `${id}-list` : undefined}
        onClick={() => (open ? setOpen(false) : show())}
      >
        <span className="dd-v" id={`${id}-v`}>{cur ? cur.label : '—'}{detailInButton && cur?.detail && <span className="dd-d"> · {cur.detail}</span>}</span>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" /></svg>
      </button>
      {open && (
        <div className="dd-pop" role="listbox" id={`${id}-list`} aria-labelledby={`${id}-k`} ref={list}
          aria-activedescendant={`${id}-o${hi}`} tabIndex={-1}>
          {options.map((o, i) => (
            <div
              key={o.value} id={`${id}-o${i}`} data-i={i} role="option" aria-selected={o.value === value}
              className={`dd-opt${i === hi ? ' hi' : ''}${o.value === value ? ' cur' : ''}${o.muted ? ' muted' : ''}`}
              onPointerEnter={() => setHi(i)}
              onClick={() => pick(o.value)}
            >
              <svg className="dd-check" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M1.5 5.2 4 7.5 8.5 2.5" fill="none" stroke="currentColor" strokeWidth="1.6" /></svg>
              <span>{o.label}</span>
              {o.detail && <span className="dd-d">{o.detail}</span>}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
