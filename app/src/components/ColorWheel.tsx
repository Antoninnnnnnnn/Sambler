// A colour disc: the hue around, the saturation from the centre (grey) to the
// rim (vivid). One pointer target, and one slider for the keyboard: left and
// right turn around the disc, up and down move from the centre to the rim.
// The lightness has its own slider in PaletteEditor.

import { useEffect, useRef, type CSSProperties, type KeyboardEvent, type PointerEvent } from "react";
import { fmt, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import type { Hsl } from "../themes/palette/color";

interface ColorWheelProps {
  value: Hsl;
  /** The colour itself, shown under the cursor. */
  color: string;
  label: string;
  onChange: (hue: number, saturation: number) => void;
}

const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

export function ColorWheel({ value: [hue, saturation, lightness], color, label, onChange }: ColorWheelProps) {
  const m = useMessages(COMMON).palette;
  const disc = useRef<HTMLDivElement>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const pendingCoords = useRef<{ clientX: number; clientY: number } | null>(null);
  const rafId = useRef(0);
  const angle = (hue * Math.PI) / 180;

  useEffect(
    () => () => {
      if (rafId.current) window.cancelAnimationFrame(rafId.current);
    },
    [],
  );

  const pickCoords = (clientX: number, clientY: number) => {
    const element = disc.current;
    if (!element) return;
    const box = element.getBoundingClientRect();
    const radius = box.width / 2 || 1;
    const x = clientX - (box.left + radius);
    const y = clientY - (box.top + radius);
    const turned = (Math.atan2(y, x) * 180) / Math.PI;
    onChangeRef.current((turned + 360) % 360, clamp((Math.hypot(x, y) / radius) * 100, 0, 100));
  };

  const schedulePick = (event: PointerEvent<HTMLDivElement>) => {
    pendingCoords.current = { clientX: event.clientX, clientY: event.clientY };
    if (typeof window.requestAnimationFrame !== "function") {
      pickCoords(event.clientX, event.clientY);
      pendingCoords.current = null;
      return;
    }
    if (!rafId.current) {
      rafId.current = window.requestAnimationFrame(() => {
        rafId.current = 0;
        const coords = pendingCoords.current;
        pendingCoords.current = null;
        if (coords) pickCoords(coords.clientX, coords.clientY);
      });
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? 15 : 3;
    const moves: Record<string, [number, number]> = {
      ArrowRight: [step, 0],
      ArrowLeft: [-step, 0],
      ArrowUp: [0, step],
      ArrowDown: [0, -step],
    };
    const move = moves[event.key];
    if (!move) return;
    event.preventDefault();
    onChange((hue + move[0] + 360) % 360, clamp(saturation + move[1], 0, 100));
  };

  return (
    <div
      ref={disc}
      className="color-wheel"
      // Always drawn light enough to tell the hues apart, even for a near-black.
      style={{ "--wheel-l": `${clamp(lightness, 34, 78)}%` } as CSSProperties}
      role="slider"
      tabIndex={0}
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={360}
      aria-valuenow={Math.round(hue)}
      aria-valuetext={fmt(m.wheelValueText, { hue: Math.round(hue), saturation: Math.round(saturation) })}
      onKeyDown={onKeyDown}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        event.currentTarget.setPointerCapture?.(event.pointerId);
        pickCoords(event.clientX, event.clientY);
      }}
      onPointerMove={(event) => {
        if (event.buttons & 1) schedulePick(event);
      }}
    >
      <span
        className="color-wheel__cursor"
        style={{
          left: `${50 + Math.cos(angle) * saturation * 0.5}%`,
          top: `${50 + Math.sin(angle) * saturation * 0.5}%`,
          background: color,
        }}
      />
    </div>
  );
}
