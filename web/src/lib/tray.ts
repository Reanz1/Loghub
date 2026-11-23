/**
 * Folding a guest tray shut and opening it again (the stamped name is the
 * toggle).
 *
 * Papercraft ("paper"): the tray is a cardboard box with two top flaps, one
 * hinged at the back rim (above the header row, which stays on top like the
 * labels stuck on the lid) and one at the front rim. Shut, the back flap
 * swings over the contents, throwing its shadow on them, and lands with a
 * small knock; the front one follows and lies over it; the inside darkens as
 * the light is shut out; the box flattens down to a closed lid just below the
 * header row and a strip of brown packing tape is laid along the seam from
 * the left. Open, the
 * tape peels off, the box rises to its full height, the front flap and then
 * the back one swing up and out of the box (each shaded by its angle to the
 * key light, like the sheet's folds), and the folded boxes inside drop into
 * place one after another and settle; notes fade up.
 * Minimal ("simple"): a calm height and opacity collapse.
 * Reduced motion ("fade"): a 150 ms fade, nothing moves.
 *
 * Interruption: toggling mid-move reads where every part is (computed style)
 * and plays the other way from there, each part taking the share of its
 * normal time that it still has to go.
 *
 * Like fold.ts and slide.ts: a pure, unit-tested plan and a thin Web
 * Animations runner. The tray height is animated once per toggle between
 * two measured heights; everything else is transform and opacity.
 *
 * Markup inside the tray (the runner gets the elements, see TrayEls):
 *   [data-tray-body]   the part under the header whose height moves
 *     [data-tray-well]   clips the floor while it moves
 *       [data-floor]       the boxes or a note ([data-box], .tray-note)
 *     [data-dark]        the inside darkening as the flaps shut
 *     [data-lid]         the flaps and the tape, and under them
 *       [data-cast]        the back flap's shadow on the contents
 *       [data-flap="back|front"]  each with [data-shade] and [data-shine]
 *       [data-tape]
 */
import { FADE_MS, faceLight, modeFor, type FoldMode } from './fold';

export type TrayMode = FoldMode;
export type TrayDir = 'close' | 'open';
export { FADE_MS, modeFor };

/** Where a tray is, in the plan's own units. */
export interface TrayState {
  /** Height of the part under the header: 0 the closed lid, 1 the whole floor. */
  height: number;
  /** Flap angles, degrees: 0 flat over the box, FLAP_OPEN standing clear of it. */
  back: number;
  front: number;
  /** How dark the inside is, 0..1 (of DARK_MAX). */
  dark: number;
  /** How much of the tape is laid, 0..1. */
  tape: number;
  /** Opacity of the floor's contents (minimal and reduced motion). */
  content: number;
  /** Opacity of the lid as a whole (reduced motion). */
  lid: number;
}

/** Past upright: the flap shows its back (hidden) and is out of sight. */
export const FLAP_OPEN = 96;
/** The darkest the inside gets under shut flaps. */
export const DARK_MAX = 0.55;
/** How far a box falls into the tray, px. */
export const DROP_Y = 16;

export const PAPER_MAX = 700;
export const SIMPLE_MAX = 240;
/** No step, however little it has left, runs shorter than this. */
export const MIN_STEP = 90;

export type Part = 'height' | 'back' | 'front' | 'dark' | 'tape' | 'content' | 'lid' | `item:${number}`;
/** How a step gets from its start to its end value. `ease` is two keyframes with CSS easing; the others are sampled. */
export type Curve = 'ease' | 'land' | 'swing' | 'drop';

export interface Step {
  part: Part;
  delay: number;
  duration: number;
  easing: string;
  curve: Curve;
  from: number;
  to: number;
}

const EASE_MOVE = 'cubic-bezier(.45,0,.2,1)';
const EASE_OUT = 'cubic-bezier(.2,0,0,1)';
const EASE_IN = 'cubic-bezier(.5,0,.9,.6)';

/** The resting state each way. Paper keeps the contents opaque under the lid; the others fade them. */
export function rest(mode: TrayMode, dir: TrayDir): TrayState {
  const open = dir === 'open';
  return {
    height: open ? 1 : 0,
    back: open ? FLAP_OPEN : 0,
    front: open ? FLAP_OPEN : 0,
    dark: open ? 0 : 1,
    tape: open ? 0 : 1,
    content: open || mode === 'paper' ? 1 : 0,
    lid: open && mode === 'fade' ? 0 : 1,
  };
}

type Base = Omit<Step, 'from' | 'to'> & { part: Exclude<Part, `item:${number}`> };
const s = (part: Base['part'], delay: number, duration: number, easing = 'linear', curve: Curve = 'ease'): Base => ({
  part,
  delay,
  duration,
  easing,
  curve,
});

/** The full move each way, from rest to rest, without the boxes dropping in. */
function moves(mode: TrayMode, dir: TrayDir): Base[] {
  if (mode === 'fade') return [s('content', 0, FADE_MS), s('lid', 0, FADE_MS)];
  if (mode === 'simple') {
    return dir === 'close'
      ? [s('height', 0, 220, EASE_MOVE), s('content', 0, 150, EASE_OUT)]
      : [s('height', 0, 240, EASE_MOVE), s('content', 60, 180, EASE_OUT)];
  }
  if (dir === 'close') {
    return [
      s('back', 0, 290, 'linear', 'land'),
      s('front', 70, 290, 'linear', 'land'),
      s('dark', 0, 360, EASE_OUT),
      s('height', 290, 250, EASE_MOVE),
      s('tape', 470, 170, EASE_OUT),
    ];
  }
  return [
    s('tape', 0, 110, EASE_IN),
    s('height', 50, 260, EASE_MOVE),
    s('front', 170, 250, 'linear', 'swing'),
    s('back', 220, 250, 'linear', 'swing'),
    s('dark', 170, 300, EASE_OUT),
  ];
}

/** Boxes drop in from here, one after another, each over ITEM_MS, all done by PAPER_MAX. */
export const ITEM_AT = 260;
export const ITEM_MS = 240;
export const ITEM_GAP = 50;

/** When item `i` of `n` starts dropping in. */
export function itemDelay(i: number, n: number): number {
  const gap = n > 1 ? Math.min(ITEM_GAP, (PAPER_MAX - ITEM_AT - ITEM_MS) / (n - 1)) : 0;
  return Math.round(ITEM_AT + i * gap);
}

/**
 * The plan for one move. `from` is where the tray is now when the move
 * interrupts another one (null: from rest). `items` is how many boxes or
 * notes drop in on a full paper open. Pure; the source of truth for timings.
 */
export function plan(mode: TrayMode, dir: TrayDir, from: TrayState | null = null, items = 0): Step[] {
  const start = rest(mode, dir === 'open' ? 'close' : 'open');
  const end = rest(mode, dir);
  const at = from ?? start;
  const full = moves(mode, dir);
  // How much of each part is still to go, and of the move as a whole.
  const left = (b: Base) => {
    const range = Math.abs(end[b.part] - start[b.part]);
    return range === 0 ? 0 : Math.min(1, Math.abs(end[b.part] - at[b.part]) / range);
  };
  // The move as a whole is as far along as its box and flaps (the tape and
  // the light inside follow them).
  const k = from ? Math.max(0, ...full.filter((b) => b.part !== 'tape' && b.part !== 'dark').map(left)) : 1;
  const out: Step[] = [];
  for (const b of full) {
    // A part already where it is going still gets its (short) step: it holds
    // it there, over the tray's rest styles, until the move is let go.
    const r = left(b);
    out.push({
      ...b,
      delay: Math.round(b.delay * k),
      duration: from ? Math.max(MIN_STEP, Math.round(b.duration * r)) : b.duration,
      from: at[b.part],
      to: end[b.part],
    });
  }
  // Only a tray opening from shut has its boxes drop in; mid-move they are already in place under the flaps.
  if (mode === 'paper' && dir === 'open' && !from) {
    for (let i = 0; i < items; i++) {
      out.push({ part: `item:${i}`, delay: itemDelay(i, items), duration: ITEM_MS, easing: 'linear', curve: 'drop', from: 0, to: 1 });
    }
  }
  return out;
}

/** When the last step of a plan ends. */
export const totalMs = (steps: Step[]): number => steps.reduce((m, st) => Math.max(m, st.delay + st.duration), 0);

// ---------- curves ----------

const clamp01 = (p: number) => Math.min(1, Math.max(0, p));
const smooth = (p: number) => (p < 0.5 ? 4 * p * p * p : 1 - (-2 * p + 2) ** 3 / 2);

/**
 * A flap falling shut (0..1 of the way): it tips over slowly, falls faster,
 * knocks on the box and bounces up a hair before it lies still.
 */
export function land(p: number): number {
  p = clamp01(p);
  const k = 0.78;
  if (p <= k) return (p / k) ** 2.2;
  const r = (p - k) / (1 - k);
  return 1 - 0.05 * Math.sin(Math.PI * r) * (1 - r);
}

/** A flap swung open: picks up speed, then slows as it stands up and tips out of the box. */
export const swing = (p: number): number => smooth(clamp01(p));

/** A box dropping into the tray: falls, dips a hair below its place, settles. */
export function drop(p: number): number {
  p = clamp01(p);
  const k = 0.62;
  if (p <= k) return 1.04 * (1 - (1 - p / k) ** 2);
  const r = (p - k) / (1 - k);
  return 1 + 0.04 * (1 - r) ** 2 * (1 + 2 * r) * Math.cos(Math.PI * r);
}

const CURVES: Record<Exclude<Curve, 'ease'>, (p: number) => number> = { land, swing, drop };

/** A sampled step's value at time `p` (0..1). */
export function valueAt(step: Step, p: number): number {
  const f = step.curve === 'ease' ? p : CURVES[step.curve](p);
  return step.from + (step.to - step.from) * f;
}

// ---------- the cardboard ----------

/** Back flap turns its far edge towards the camera with a positive rotateX, the front one with a negative. */
const SIGN = { back: 1, front: -1 } as const;
export type Flap = keyof typeof SIGN;

export const flapTransform = (flap: Flap, angle: number): string => `rotateX(${(SIGN[flap] * angle).toFixed(2)}deg)`;

/** Opacity of a flap: there while it is over the box, gone once it tips past upright. */
export const flapOpacity = (angle: number): number => (angle < 90 ? 1 : 0);

/**
 * Light on the flap's outside at `angle`, against the flat lid. Standing, the
 * back flap faces the front of the box, away from the key light (top left),
 * and darkens; the front flap faces it and catches it.
 */
export function flapLight(flap: Flap, angle: number): { shade: number; shine: number } {
  const a = (angle * Math.PI) / 180;
  return faceLight([0, SIGN[flap] * Math.sin(a), Math.cos(a)]);
}

const SAMPLES = 16;
const samples = (n = SAMPLES) => Array.from({ length: n + 1 }, (_, i) => i / n);

/**
 * The shadow a back flap throws on what is under it, as a scale of the flap's
 * own footprint (from the hinge) and an opacity: a soft edge just past the
 * flap's free edge, moving with it. None while the flap stands up over the
 * rim (it would read as a dark sheet ahead of the cardboard) or lies flat.
 */
export function castShadow(angle: number): { reach: number; opacity: number } {
  const a = (Math.min(90, Math.max(0, angle)) * Math.PI) / 180;
  const reach = Math.cos(a) + 0.22 * Math.sin(a);
  const leaning = clamp01((90 - angle) / 24);
  return { reach: +reach.toFixed(4), opacity: +(0.55 * Math.sin(a) ** 0.7 * leaning).toFixed(3) };
}

/** Keyframes of a flap step: the flap itself, its shade and shine, and (back flap) its shadow. */
export function flapFrames(flap: Flap, step: Step): { flap: Keyframe[]; shade: Keyframe[]; shine: Keyframe[]; cast: Keyframe[] } {
  const out = { flap: [] as Keyframe[], shade: [] as Keyframe[], shine: [] as Keyframe[], cast: [] as Keyframe[] };
  for (const p of samples()) {
    const a = valueAt(step, p);
    const l = flapLight(flap, a);
    out.flap.push({ transform: flapTransform(flap, a), opacity: flapOpacity(a), offset: p });
    out.shade.push({ opacity: l.shade, offset: p });
    out.shine.push({ opacity: l.shine, offset: p });
    if (flap === 'back') {
      const c = castShadow(a);
      out.cast.push({ transform: `scaleY(${c.reach})`, opacity: c.opacity, offset: p });
    }
  }
  return out;
}

/**
 * How dark the inside is (0..1 of DARK_MAX) with the flaps at these angles.
 * Light gets in through the gap between them, so it only goes dark as they
 * close over the box, and most of it in the last part, as the gap narrows.
 */
export function darkness(back: number, front: number): number {
  const cover = (a: number) => Math.cos((Math.min(90, Math.max(0, a)) * Math.PI) / 180);
  const shut = clamp01((cover(back) + cover(front)) / 2);
  return +(shut ** 3).toFixed(4);
}

/**
 * Keyframes of the inside's darkness over `[start, end]` ms, sampled from
 * where both flaps are at each moment, so it never runs ahead of them.
 */
export function darkFrames(flaps: Step[], start: number, end: number): Keyframe[] {
  const at = (part: Flap, t: number) => {
    const f = flaps.find((x) => x.part === part);
    return f ? valueAt(f, clamp01((t - f.delay) / Math.max(1, f.duration))) : 0;
  };
  return samples(24).map((p) => {
    const t = start + p * (end - start);
    return { opacity: +(DARK_MAX * darkness(at('back', t), at('front', t))).toFixed(4), offset: p };
  });
}

/** Keyframes of a box or note dropping in. */
export function dropFrames(step: Step): Keyframe[] {
  return samples().map((p) => {
    const d = valueAt(step, p);
    return { translate: `0px ${(-DROP_Y * (1 - d)).toFixed(2)}px`, opacity: +clamp01(p * 3).toFixed(3), offset: p };
  });
}

/** The tape: laid from the left; peeled off from the left too, lifting as it goes. */
export function tapeFrames(step: Step): Keyframe[] {
  if (step.to >= step.from) {
    return [
      { transform: `scaleX(${step.from.toFixed(3)})`, transformOrigin: 'left center', opacity: 1 },
      { transform: `scaleX(${step.to.toFixed(3)})`, transformOrigin: 'left center', opacity: 1 },
    ];
  }
  const lift = (v: number) => `translate3d(0px,${(-3 * (1 - v)).toFixed(2)}px,0px) scaleX(${v.toFixed(3)})`;
  return [
    { transform: lift(step.from), transformOrigin: 'right center', opacity: 1 },
    { transform: lift(step.to), transformOrigin: 'right center', opacity: step.to > 0 ? 1 : 0.4 },
  ];
}

// ---------- the runner ----------

export interface TrayEls {
  body: HTMLElement;
  floor: HTMLElement;
  lid: HTMLElement | null;
  back: HTMLElement | null;
  front: HTMLElement | null;
  tape: HTMLElement | null;
  dark: HTMLElement | null;
  cast: HTMLElement | null;
}

/** The elements of a tray, from its root. */
export function trayEls(root: HTMLElement): TrayEls | null {
  const q = (sel: string) => root.querySelector<HTMLElement>(sel);
  const body = q('[data-tray-body]');
  const floor = q('[data-floor]');
  if (!body || !floor) return null;
  return {
    body,
    floor,
    lid: q('[data-lid]'),
    back: q('[data-flap="back"]'),
    front: q('[data-flap="front"]'),
    tape: q('[data-tape]'),
    dark: q('[data-dark]'),
    cast: q('[data-cast]'),
  };
}

/** Heights the body moves between, px: the closed lid and the whole floor. */
export interface Heights {
  lid: number;
  full: number;
}

export function heights(els: TrayEls): Heights {
  const lid = parseFloat(getComputedStyle(els.body).getPropertyValue('--lid-h')) || 0;
  return { lid, full: Math.max(lid, els.floor.offsetHeight) };
}

/** Where a tray is now, mid-move or not. Read before the running move is cancelled. */
export function readState(els: TrayEls, h: Heights): TrayState {
  const angle = (el: HTMLElement | null) => {
    if (!el) return 0;
    const t = getComputedStyle(el).transform;
    if (!t || t === 'none') return 0;
    const m = new DOMMatrixReadOnly(t);
    return Math.abs((Math.atan2(m.m23, m.m22) * 180) / Math.PI);
  };
  const scaleX = (el: HTMLElement | null) => {
    if (!el) return 1;
    const t = getComputedStyle(el).transform;
    if (!t || t === 'none') return 1;
    const m = new DOMMatrixReadOnly(t);
    return Math.hypot(m.a, m.b);
  };
  const opacity = (el: HTMLElement | null) => (el ? Number(getComputedStyle(el).opacity) : 1);
  const span = h.full - h.lid;
  return {
    height: span > 0 ? clamp01((els.body.getBoundingClientRect().height - h.lid) / span) : 1,
    back: angle(els.back),
    front: angle(els.front),
    dark: els.dark ? clamp01(opacity(els.dark) / DARK_MAX) : 0,
    tape: scaleX(els.tape),
    content: opacity(els.floor),
    lid: opacity(els.lid),
  };
}

export const canAnimate = (): boolean => typeof Element !== 'undefined' && typeof Element.prototype.animate === 'function';

/** The boxes and notes that drop in, in reading order. */
const itemsOf = (floor: HTMLElement) => [...floor.querySelectorAll<HTMLElement>('[data-box], .tray-note')];

/** Starts a move. The caller cancels the returned animations once they are done (the tray's classes hold the rest state). */
export function run(els: TrayEls, mode: TrayMode, dir: TrayDir, from: TrayState | null, h: Heights): Animation[] {
  const items = itemsOf(els.floor);
  const steps = plan(mode, dir, from, items.length);
  const anims: Animation[] = [];
  const add = (el: Element | null, frames: Keyframe[], st: Step) => {
    if (el) anims.push(el.animate(frames, { delay: st.delay, duration: st.duration, easing: st.easing, fill: 'both' }));
  };
  const px = (v: number) => `${(h.lid + (h.full - h.lid) * v).toFixed(1)}px`;
  for (const st of steps) {
    switch (st.part) {
      case 'height':
        add(els.body, [{ height: px(st.from) }, { height: px(st.to) }], st);
        break;
      case 'back':
      case 'front': {
        const el = els[st.part];
        const f = flapFrames(st.part, st);
        add(el, f.flap, st);
        add(el?.querySelector('[data-shade]') ?? null, f.shade, st);
        add(el?.querySelector('[data-shine]') ?? null, f.shine, st);
        if (st.part === 'back') add(els.cast, f.cast, st);
        break;
      }
      case 'dark': {
        // Over the flaps' own window, from their angles (not on its own curve).
        const flaps = steps.filter((x) => x.part === 'back' || x.part === 'front');
        if (flaps.length === 0) {
          add(els.dark, [{ opacity: st.from * DARK_MAX }, { opacity: st.to * DARK_MAX }], st);
          break;
        }
        const start = Math.min(...flaps.map((f) => f.delay));
        const end = Math.max(...flaps.map((f) => f.delay + f.duration));
        add(els.dark, darkFrames(flaps, start, end), { ...st, delay: start, duration: Math.max(1, end - start), easing: 'linear' });
        break;
      }
      case 'tape':
        add(els.tape, tapeFrames(st), st);
        break;
      case 'content':
        add(els.floor, [{ opacity: st.from }, { opacity: st.to }], st);
        break;
      case 'lid':
        add(els.lid, [{ opacity: st.from }, { opacity: st.to }], st);
        break;
      default:
        add(items[Number(st.part.slice(5))] ?? null, dropFrames(st), st);
    }
  }
  return anims;
}

/** Resolves when every animation has finished or was cancelled. */
export async function settled(anims: Animation[]): Promise<void> {
  await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
}
