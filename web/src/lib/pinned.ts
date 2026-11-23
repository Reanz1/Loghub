/**
 * Temporary notes ("Stopped.", "add a collector", "No boxes match the
 * filter") and the rubber-stamped guest names.
 *
 * Papercraft: a note is a slip of notepad paper pushpinned to the cardboard
 * or the felt, a little crooked; when the situation it describes is over it
 * is pulled off: the pin comes out first, then the slip lifts towards the
 * camera and is gone. Reduced motion: a short fade. Minimal: it just goes.
 *
 * A name is stamped by hand: each one a little rotated, and its ink patchy in
 * a different place (an offset into the shared ink texture).
 */
import type { TransitionConfig } from 'svelte/transition';
import { FADE_MS, modeFor } from './fold';

/** How long the pull-off takes, ms; the pin comes out in the first part. */
export const UNPIN_MS = 300;
export const PIN_OUT = 0.3;

/** A stable hash of `key` in 0..1, as many as asked for. */
function hash(key: string, n: number): number[] {
  let h = 0x811c9dc5;
  for (let i = 0; i < key.length; i++) h = Math.imul(h ^ key.charCodeAt(i), 0x01000193);
  const out: number[] = [];
  for (let i = 0; i < n; i++) {
    h = Math.imul(h ^ (h >>> 15), 0x2c1b3c6d);
    h = Math.imul(h ^ (h >>> 12), 0x297a2d39);
    h ^= h >>> 15;
    out.push((h >>> 0) / 4294967296);
  }
  return out;
}

export interface Look {
  /** Note tilt, degrees: never quite straight, at most about 2 either way. */
  note: number;
  /** Which pin colour (0..3). */
  pin: number;
  /** Stamp tilt, degrees. */
  stamp: number;
  /** Where in the ink texture this stamp's impression falls, px. */
  inkX: number;
  inkY: number;
}

/** The hand-made variation of one guest's note and stamp. */
export function lookOf(key: string): Look {
  const [a, b, c, d, e] = hash(key, 5);
  const t = (a - 0.5) * 2.6;
  return {
    note: +(t + Math.sign(t || 1) * 0.5).toFixed(2),
    pin: Math.floor(b * 4),
    stamp: +(-0.6 - c * 2.2).toFixed(2),
    inkX: Math.round(d * 200),
    inkY: Math.round(e * 70),
  };
}

const lift = (u: number) => Math.min(1, Math.max(0, (u - PIN_OUT) / (1 - PIN_OUT)));

/**
 * Svelte `out:` transition for a pinned note. The note is taken out of the
 * flow where it is, so whatever replaces it does not wait for it.
 */
export function unpin(node: HTMLElement): TransitionConfig {
  const mode = modeFor();
  if (mode === 'simple') return { duration: 0 };
  if (node.offsetParent) {
    const { offsetLeft: left, offsetTop: top, offsetWidth: width } = node;
    Object.assign(node.style, {
      position: 'absolute',
      left: `${left}px`,
      top: `${top}px`,
      width: `${width}px`,
      margin: '0',
      zIndex: '3',
      pointerEvents: 'none',
    });
  }
  if (mode === 'fade') return { duration: FADE_MS, css: (t) => `opacity: ${t.toFixed(3)}` };
  node.classList.add('is-unpinning');
  return {
    duration: UNPIN_MS,
    css: (_t, u) => {
      const p = lift(u);
      const e = p * p;
      return (
        `opacity: ${(1 - e).toFixed(3)};` +
        `transform: translate(${(e * 10).toFixed(2)}px, ${(-p * 16).toFixed(2)}px) rotate(${(e * 6).toFixed(2)}deg) scale(${(1 + p * 0.06).toFixed(3)});` +
        // lifted towards the camera, it throws a longer, softer shadow
        `box-shadow: 0 1px 1px rgba(40, 20, 0, ${(0.3 * (1 - p)).toFixed(3)}), ` +
        `${(2 + p * 10).toFixed(1)}px ${(8 + p * 18).toFixed(1)}px ${(8 + p * 18).toFixed(1)}px -5px rgba(40, 20, 0, 0.45)`
      );
    },
  };
}
