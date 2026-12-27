// A colour disc: the hue around, the saturation from the centre (grey) to the
// rim (vivid). One pointer target, and one slider for the keyboard: left and
// right turn around the disc, up and down move from the centre to the rim.
// The lightness has its own slider in PaletteEditor.

import { useRef, type CSSProperties, type KeyboardEvent, type PointerEvent } from "react";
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
  const angle = (hue * Math.PI) / 180;

  const pick = (event: PointerEvent<HTMLDivElement>) => {
    const box = disc.current!.getBoundingClientRect();
    const radius = box.width / 2 || 1;
    const x = event.clientX - (box.left + radius);
    const y = event.clientY - (box.top + radius);
    const turned = (Math.atan2(y, x) * 180) / Math.PI;
    onChange((turned + 360) % 360, clamp((Math.hypot(x, y) / radius) * 100, 0, 100));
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
        pick(event);
      }}
      onPointerMove={(event) => {
        if (event.buttons & 1) pick(event);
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
