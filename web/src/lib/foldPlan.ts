/**
 * The pure part of the fold choreography (see fold.ts): the timing plan, the
 * paper model (hinge angles, light, shadows) and the keyframe maths. No DOM.
 */
import { EASE_MOVE, EASE_OUT, FADE_MS, clamp01, samples, smooth, type Mode } from './motion';

export type Direction = 'unfold' | 'fold';
/** The folds of the sheet: the top and bottom rows and the right column. */
export type Hinge = 'top' | 'bottom' | 'right';
export type Part =
  | 'lift'
  | 'drop'
  | 'boxOut'
  | 'boxIn'
  | 'scrimIn'
  | 'scrimOut'
  | 'sheetIn'
  | 'sheetOut'
  | 'moveIn'
  | 'moveOut'
  | `open:${Hinge}`
  | `close:${Hinge}`
  | 'contentIn'
  | 'contentOut';

export interface Step {
  part: Part;
  delay: number;
  duration: number;
  easing: string;
}

export const MAX_MS = 1100;
/** Order the folds open in; folding closes them in reverse. */
export const HINGE_ORDER: readonly Hinge[] = ['top', 'bottom', 'right'];

const EASE_LIFT = 'cubic-bezier(.2,.7,.3,1)';

const step = (part: Part, delay: number, duration: number, easing = EASE_OUT): Step => ({
  part,
  delay,
  duration,
  easing,
});

/** The timing plan for one move. Pure; the source of truth for the timings. */
export function plan(mode: Mode, dir: Direction): Step[] {
  if (mode === 'fade') {
    return dir === 'unfold'
      ? [step('boxOut', 0, 1, 'linear'), step('scrimIn', 0, FADE_MS), step('sheetIn', 0, FADE_MS)]
      : [step('sheetOut', 0, FADE_MS), step('scrimOut', 0, FADE_MS), step('boxIn', 0, 1, 'linear')];
  }
  if (mode === 'simple') {
    return dir === 'unfold'
      ? [
          step('boxOut', 120, 1, 'linear'),
          step('scrimIn', 0, 220),
          step('sheetIn', 0, 120),
          step('moveIn', 0, 240, EASE_MOVE),
          step('contentIn', 120, 140),
        ]
      : [
          step('contentOut', 0, 80),
          step('moveOut', 60, 220, EASE_MOVE),
          step('scrimOut', 60, 220),
          step('sheetOut', 220, 60),
          step('boxIn', 220, 1, 'linear'),
        ];
  }
  // Hinges are sampled (linear here, the curve is in the keyframes).
  if (dir === 'unfold') {
    return [
      // The box lifts, then the folded sheet takes its place in one frame
      // (never a see-through sheet over the box) and travels.
      step('lift', 0, 120, EASE_LIFT),
      step('scrimIn', 120, 300),
      step('sheetIn', 120, 1, 'linear'),
      step('boxOut', 120, 1, 'linear'),
      step('moveIn', 120, 280, EASE_MOVE),
      step('open:top', 380, 240, 'linear'),
      step('open:bottom', 480, 240, 'linear'),
      step('open:right', 700, 280, 'linear'),
      // The text is printed on the panels while they move (foldPrint.ts), so
      // the live content only takes over once the paper lies flat.
      step('contentIn', 980, 1, 'linear'),
    ];
  }
  return [
    step('contentOut', 0, 1, 'linear'),
    step('close:right', 60, 240, 'linear'),
    step('close:bottom', 270, 200, 'linear'),
    step('close:top', 390, 200, 'linear'),
    step('moveOut', 560, 280, EASE_MOVE),
    step('scrimOut', 560, 280),
    step('sheetOut', 840, 1, 'linear'),
    step('boxIn', 840, 1, 'linear'),
    step('drop', 840, 140, EASE_LIFT),
  ];
}

// ---------- the paper model ----------

interface HingeSpec {
  axis: 'X' | 'Y';
  /** Angle when folded. The flap turns towards the camera to get there. */
  folded: number;
  /**
   * Offset when folded, px: depth keeps the layers apart (and in order: the
   * bottom row lies under the top one), x and y are the hand-folded slop that
   * lets the lower layers show along the bottom and right edges.
   */
  slop: [number, number, number];
}
export const HINGES: Record<Hinge, HingeSpec> = {
  top: { axis: 'X', folded: -180, slop: [-1, -1.5, 4.6] },
  bottom: { axis: 'X', folded: 180, slop: [3, 5.5, 2.6] },
  right: { axis: 'Y', folded: -180, slop: [2, 3.5, 1.2] },
};

/** The six panels: the left column l0..l2 and the right column r0..r2, top down. */
export type PanelId = 'l0' | 'l1' | 'l2' | 'r0' | 'r1' | 'r2';
/** Which folds carry each panel: the row it is in, then the column. */
export const CARRIED: Record<PanelId, { row?: 'top' | 'bottom'; col?: 'right' }> = {
  l0: { row: 'top' },
  r0: { row: 'top', col: 'right' },
  l1: {},
  r1: { col: 'right' },
  l2: { row: 'bottom' },
  r2: { row: 'bottom', col: 'right' },
};

/** How far a flap has opened (0 folded, 1 flat), with a springy overshoot. */
export function openProgress(p: number): number {
  p = clamp01(p);
  const k = 0.68;
  const over = 0.035;
  if (p <= k) return (1 + over) * smooth(p / k);
  const r = (p - k) / (1 - k);
  // Hermite falloff (flat at both ends) times half a wobble: past flat, back
  // a little under, then still.
  return 1 + over * (1 - r) ** 2 * (1 + 2 * r) * Math.cos(1.5 * Math.PI * r);
}

/** Angle of a hinge at progress `p` (0..1) of its open or close step, degrees. */
export function hingeAngle(h: Hinge, dir: Direction, p: number): number {
  const opened = dir === 'unfold' ? openProgress(p) : 1 - smooth(clamp01(p));
  return HINGES[h].folded * (1 - opened);
}

export function hingeTransform(h: Hinge, angle: number): string {
  const { axis, folded, slop } = HINGES[h];
  const k = Math.min(1, Math.abs(angle / folded));
  const [x, y, z] = slop.map((v) => (v * k).toFixed(2));
  return `translate3d(${x}px,${y}px,${z}px) rotate${axis}(${angle.toFixed(2)}deg)`;
}

const LIGHT = (() => {
  const v = [-0.42, -0.58, 0.7];
  const n = Math.hypot(...v);
  return v.map((x) => x / n) as [number, number, number];
})();
const AMBIENT = 0.42;

/** World normal of a panel's inside face, from its row and column angles. */
function normal(rowDeg: number, colDeg: number): [number, number, number] {
  const ar = (rowDeg * Math.PI) / 180;
  const ac = (colDeg * Math.PI) / 180;
  return [Math.sin(ac), -Math.cos(ac) * Math.sin(ar), Math.cos(ac) * Math.cos(ar)];
}

/**
 * Light on a face against a flat face: shade (a dark wash) when it is turned
 * away from the key light, shine (a pale one) when it is turned towards it.
 */
export function faceLight(n: [number, number, number]): { shade: number; shine: number } {
  const lit = (d: number) => AMBIENT + (1 - AMBIENT) * Math.max(0, d);
  const rel = lit(n[0] * LIGHT[0] + n[1] * LIGHT[1] + n[2] * LIGHT[2]) / lit(LIGHT[2]);
  return {
    shade: +Math.min(0.72, Math.max(0, (1 - rel) * 1.05)).toFixed(3),
    shine: +Math.min(0.45, Math.max(0, (rel - 1) * 1.5)).toFixed(3),
  };
}

/** Angle of the other fold carrying a panel while `h` moves: still folded if it opens later. */
function heldAngle(other: Hinge | undefined, h: Hinge): number {
  if (!other || other === h) return 0;
  return HINGE_ORDER.indexOf(other) > HINGE_ORDER.indexOf(h) ? HINGES[other].folded : 0;
}

/** Shade and shine keyframes of both faces of `panel` while hinge `h` moves. */
export function lightFrames(
  panel: PanelId,
  h: Hinge,
  dir: Direction,
): Record<'in' | 'out', { shade: Keyframe[]; shine: Keyframe[] }> {
  const { row, col } = CARRIED[panel];
  const out = { in: { shade: [] as Keyframe[], shine: [] as Keyframe[] }, out: { shade: [] as Keyframe[], shine: [] as Keyframe[] } };
  for (const p of samples()) {
    const a = hingeAngle(h, dir, p);
    const rowDeg = row === h ? a : heldAngle(row, h);
    const colDeg = col === h ? a : heldAngle(col, h);
    const n = normal(rowDeg, colDeg);
    for (const [face, m] of [
      ['in', n],
      ['out', [-n[0], -n[1], -n[2]]],
    ] as const) {
      const l = faceLight(m as [number, number, number]);
      out[face].shade.push({ opacity: l.shade, offset: p });
      out[face].shine.push({ opacity: l.shine, offset: p });
    }
  }
  return out;
}

/**
 * The shadow a turning fold throws on the paper it opens from, by its angle:
 * none while it lies on it or lies flat, deepest while it stands over it.
 */
export function castShadow(angle: number): number {
  const s = Math.sin((Math.abs(angle) * Math.PI) / 180);
  return +(0.6 * Math.max(0, s) ** 1.2).toFixed(3);
}

/** Panels a fold carries. */
export const carriedBy = (h: Hinge) =>
  (Object.keys(CARRIED) as PanelId[]).filter((p) => CARRIED[p].row === h || CARRIED[p].col === h);

// The shadow the sheet casts: the part of it that lies open, as seen from
// above. Each fold adds its row or column by how far it reaches out over the
// board (0 while it lies on the panel it folds over or stands up, 1 flat), so
// the shadow grows exactly as the paper does.
const footprint = (top: number, bottom: number, right: number) => {
  const y = 33.333 * (1 - top);
  const sx = 0.5 * (1 + right);
  const sy = (1 + top + bottom) / 3;
  return `translate3d(6px,10px,0px) translate(0%,${y.toFixed(3)}%) scale(${sx.toFixed(4)},${sy.toFixed(4)})`;
};

/**
 * How strong the shadow on the board is while the folded sheet is carried
 * (the shadow in the air, [data-air], carries the rest). The shadow never
 * moves against the paper: an offset one reads as a second, see-through
 * sheet sliding out from under it.
 */
export const CARRIED_CAST = 0.45;

/** Angle of hinge `h` at time `t` (ms) of a plan: folded before its step, flat after (or the reverse). */
export function angleAt(steps: Step[], dir: Direction, h: Hinge, t: number): number {
  const s = steps.find((x) => x.part === `${dir === 'unfold' ? 'open' : 'close'}:${h}`);
  const [before, after] = dir === 'unfold' ? [HINGES[h].folded, 0] : [0, HINGES[h].folded];
  if (!s || t <= s.delay) return s ? before : 0;
  if (t >= s.delay + s.duration) return after;
  return hingeAngle(h, dir, (t - s.delay) / s.duration);
}

/** How far a fold at `angle` reaches out over the board: 0 folded or standing, 1 flat. */
export const reach = (angle: number): number => +Math.max(0, Math.cos((angle * Math.PI) / 180)).toFixed(4);

/** The sheet's shadow transform at time `t` of a plan, from where every fold is then. */
export function castAt(steps: Step[], dir: Direction, t: number): string {
  const r = (h: Hinge) => reach(angleAt(steps, dir, h, t));
  return footprint(r('top'), r('bottom'), r('right'));
}

/**
 * When the right column comes off the left one (unfold) or has closed over it
 * (fold), ms into the plan; null for a plan without that fold.
 */
export function columnShutAt(steps: Step[], dir: Direction): number | null {
  const right = steps.find((x) => x.part === (dir === 'unfold' ? 'open:right' : 'close:right'));
  if (!right) return null;
  return dir === 'unfold' ? right.delay : right.delay + right.duration;
}
