/**
 * Fold and unfold choreography for a log box and its full sheet.
 *
 * Papercraft ("paper"): the sheet is a map fold, two columns by three rows.
 * Folded, the right column lies over the left one and the double strip is
 * letter-folded into rows, the bottom row up and then the top row down, so
 * the box on the board is the outside of the top-left panel. On a click the
 * box lifts (its shadow grows), the folded sheet takes its place and travels
 * to the centre (FLIP), then the top row opens, then the bottom row (each with
 * both columns), then the right column swings open. Each flap shades by its
 * angle to the top-left key light, overshoots flat a little and settles.
 * Folding plays it back. Minimal ("simple"): the sheet grows out of the box.
 * Reduced motion ("fade"): a 150 ms fade, nothing travels.
 *
 * Everything is created at once with delays, so the whole move is a fixed
 * list of Web Animations on transform and opacity only. Curves that CSS
 * easing cannot express (the springy hinge, the shading that follows it) are
 * sampled into keyframes.
 *
 * Markup the functions expect inside the sheet root (the dialog):
 *   [data-scrim]                    dims the board
 *   [data-sheet]                    the paper that travels
 *     [data-cast]                   its shadow on the board, the size of the whole sheet
 *     [data-air]                    its shadow while it is carried, under the base panel
 *     [data-base]                   the panel that stays put (where the box lands)
 *     [data-hinge="top|bottom|right"]   the folds ("right" may occur once per row)
 *     [data-face="<panel>-in|out"]  panel faces, each with [data-shade] and [data-shine]
 *     [data-cast-on="<hinge>"]      the shadow a standing fold throws on the face below
 *     [data-print]                  the box's print, on the outside of the top flap
 *     [data-content], [data-creases]    shown once open
 * and inside the box: [data-front] (the panel the sheet grows from) and an
 * optional [data-lift-shadow].
 */

export type FoldMode = 'paper' | 'simple' | 'fade';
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
export const FADE_MS = 150;
/** Order the folds open in; folding closes them in reverse. */
export const HINGE_ORDER: readonly Hinge[] = ['top', 'bottom', 'right'];

const EASE_LIFT = 'cubic-bezier(.2,.7,.3,1)';
const EASE_MOVE = 'cubic-bezier(.45,0,.2,1)';
const EASE_OUT = 'cubic-bezier(.2,0,0,1)';

const step = (part: Part, delay: number, duration: number, easing = EASE_OUT): Step => ({
  part,
  delay,
  duration,
  easing,
});

/** The timing plan for one move. Pure; the source of truth for the timings. */
export function plan(mode: FoldMode, dir: Direction): Step[] {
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
      // The text is printed on the panels while they move (printInside), so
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

/** When the last step of a plan ends. */
export const totalMs = (steps: Step[]): number =>
  steps.reduce((m, s) => Math.max(m, s.delay + s.duration), 0);

/** Mode from the root element's `data-style` and `data-motion`. */
export function modeFor(root: HTMLElement | undefined = globalThis.document?.documentElement): FoldMode {
  if (root?.dataset.motion === 'reduce') return 'fade';
  return root?.dataset.style === 'minimal' ? 'simple' : 'paper';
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

const smooth = (p: number) => (p < 0.5 ? 4 * p * p * p : 1 - (-2 * p + 2) ** 3 / 2);
const clamp01 = (p: number) => Math.min(1, Math.max(0, p));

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

function hingeTransform(h: Hinge, angle: number): string {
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

const SAMPLES = 16;
const samples = (n = SAMPLES) => Array.from({ length: n + 1 }, (_, i) => i / n);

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
const carriedBy = (h: Hinge) =>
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

const LIFTED = 'translate3d(0,-6px,0) scale(1.025)';
const REST = 'translate3d(0,0,0) scale(1)';
const LIFT_SCALE = 1.025;
const LIFT_Y = -6;

interface Geometry {
  /** Sheet transform that lays its base panel exactly over the (lifted) box front. */
  flip: string;
  origin: string;
  /** Print transform keyframes for moveIn (from the box to the centre). */
  print: Keyframe[] | null;
  /**
   * Where the sheet rests while its right column is still folded: shifted
   * right by a quarter of its width, so the folded part sits in the middle
   * of the screen, as in the hands of whoever opens it.
   */
  held: string;
}

/**
 * In paper mode the base panel lands on the box front, tilted and lifted like
 * the box, and the box's print is laid on the top flap at the box's own size,
 * scaled so it never distorts while the sheet changes shape; otherwise the
 * whole sheet lands on the box.
 */
function geometry(box: HTMLElement, paper: HTMLElement, mode: FoldMode): Geometry {
  const front = box.querySelector<HTMLElement>('[data-front]') ?? box;
  const fr = front.getBoundingClientRect();
  const br = box.getBoundingClientRect();
  // Size without the tilt (the bounding box of a turned element is larger).
  const fw = front.offsetWidth || fr.width;
  const fh = front.offsetHeight || fr.height;
  let cx = fr.left + fr.width / 2;
  let cy = fr.top + fr.height / 2;
  let lift = 1;
  if (mode === 'paper') {
    const bx = br.left + br.width / 2;
    const by = br.top + br.height / 2;
    cx = bx + (cx - bx) * LIFT_SCALE;
    cy = by + (cy - by) * LIFT_SCALE + LIFT_Y;
    lift = LIFT_SCALE;
  }
  const tilt = parseFloat(getComputedStyle(box).rotate) || 0;
  const baseEl = mode === 'paper' ? paper.querySelector<HTMLElement>('[data-base]') : null;
  const base = (baseEl ?? paper).getBoundingClientRect();
  const sheet = paper.getBoundingClientRect();
  const mcx = base.left + base.width / 2;
  const mcy = base.top + base.height / 2;
  const sx = (fw * lift) / Math.max(1, base.width);
  const sy = (fh * lift) / Math.max(1, base.height);

  let print: Keyframe[] | null = null;
  const printEl = paper.querySelector<HTMLElement>('[data-print]');
  if (printEl && mode === 'paper' && fw > 0 && fh > 0) {
    const cw = base.width;
    const ch = base.height;
    // `f` is how folded-away the sheet is: 1 on the box, 0 in the centre.
    // The print keeps its proportions and stays inside the flap.
    const at = (f: number) => {
      const px = 1 + (sx - 1) * f;
      const py = 1 + (sy - 1) * f;
      const u = Math.min((px * cw) / fw, (py * ch) / fh);
      return `scale(${(u / px).toFixed(4)},${(u / py).toFixed(4)}) translate(-50%,-50%)`;
    };
    printEl.style.width = `${fw}px`;
    printEl.style.height = `${fh}px`;
    printEl.style.transform = at(0);
    // moveIn eases with EASE_MOVE; with the same effect easing the offsets
    // below are in eased progress, so each keyframe sits where the sheet is.
    print = samples(12).map((e) => ({ transform: at(1 - e), offset: e }));
  }
  // The shadow in the air is the box's own lifted shadow: undo the sheet's
  // scale on the box, so the two match when the sheet takes the box's place.
  if (mode === 'paper') paper.style.setProperty('--air', (1 / Math.max(0.2, Math.sqrt(sx * sy))).toFixed(3));
  const shift = mode === 'paper' ? sheet.width / 4 : 0;
  // Same function list as the flip, so the two interpolate function by function.
  const held = `translate3d(${shift.toFixed(1)}px,0px,0) rotate(0deg) scale(1,1)`;
  return {
    held: mode === 'paper' ? held : 'none',
    flip:
      `translate3d(${(cx - mcx).toFixed(1)}px,${(cy - mcy).toFixed(1)}px,0) ` +
      `rotate(${tilt.toFixed(3)}deg) scale(${sx.toFixed(4)},${sy.toFixed(4)})`,
    origin: `${(mcx - sheet.left).toFixed(1)}px ${(mcy - sheet.top).toFixed(1)}px`,
    print,
  };
}

/** How long before the printed text first shows it is taken again, in ms. */
export const REPRINT_LEAD = 130;

/** The text printed on the panels: taken again with `refresh`, taken off with `remove`. */
interface Prints {
  refresh(): void;
  remove(): void;
}

/**
 * Prints the sheet's text on the inside of every panel, each panel showing
 * its own part, so the words fold with the paper instead of floating flat
 * over it. Call while the sheet lies flat (the panels are measured once).
 */
export function printInside(paper: HTMLElement, out: HTMLElement[] = []): Prints {
  const content = paper.querySelector<HTMLElement>('[data-content]');
  if (!content) return { refresh() {}, remove() {} };
  const c = content.getBoundingClientRect();
  const slots: { print: HTMLElement; left: string; top: string }[] = [];
  for (const face of paper.querySelectorAll<HTMLElement>('[data-face$="-in"]')) {
    const f = face.getBoundingClientRect();
    const print = document.createElement('div');
    print.className = 'inside-print';
    print.setAttribute('aria-hidden', 'true');
    print.inert = true;
    face.prepend(print);
    slots.push({ print, left: `${(c.left - f.left).toFixed(1)}px`, top: `${(c.top - f.top).toFixed(1)}px` });
    out.push(print);
  }
  let pairs: [Element[], Element[]][] = [];
  // Scrolled lists keep their place (the log usually sits at its newest line).
  const sync = () => {
    for (const [from, to] of pairs) {
      from.forEach((el, i) => {
        const t = to[i];
        if (t && (el.scrollTop || el.scrollLeft)) {
          t.scrollTop = el.scrollTop;
          t.scrollLeft = el.scrollLeft;
        }
      });
    }
  };
  const refresh = () => {
    pairs = [];
    for (const slot of slots) {
      const copy = content.cloneNode(true) as HTMLElement;
      copy.removeAttribute('data-content');
      for (const el of [copy, ...copy.querySelectorAll('[id]')]) el.removeAttribute('id');
      Object.assign(copy.style, {
        inset: 'auto',
        left: slot.left,
        top: slot.top,
        width: `${c.width.toFixed(1)}px`,
        height: `${c.height.toFixed(1)}px`,
        opacity: '1',
        transform: 'none',
        willChange: '',
      });
      slot.print.replaceChildren(copy);
      pairs.push([[content, ...content.querySelectorAll('*')], [copy, ...copy.querySelectorAll('*')]]);
    }
    sync();
    // once more a frame on: a list that draws only its visible rows settles then
    requestAnimationFrame(sync);
  };
  refresh();
  return { refresh, remove: () => slots.forEach((slot) => slot.print.remove()) };
}

type Target = { el: Element; frames: Keyframe[] };

function targets(
  s: Step,
  all: Step[],
  box: HTMLElement,   root: HTMLElement,
  paper: HTMLElement,
  geo: Geometry | null,
): Target[] {
  const part = s.part;
  const q = (sel: string, within: Element = paper) => within.querySelector(sel);
  const out: Target[] = [];
  const add = (el: Element | null, frames: Keyframe[]) => {
    if (el) out.push({ el, frames });
  };
  const liftShadow = q('[data-lift-shadow]', box);
  switch (part) {
    case 'lift':
      add(box, [{ transform: REST }, { transform: LIFTED }]);
      add(liftShadow, [{ opacity: 0 }, { opacity: 1 }]);
      break;
    case 'drop':
      add(box, [{ transform: LIFTED }, { transform: REST }]);
      add(liftShadow, [{ opacity: 1 }, { opacity: 0 }]);
      break;
    case 'boxOut':
      add(box, [{ opacity: 1 }, { opacity: 0 }]);
      break;
    case 'boxIn':
      add(box, [{ opacity: 0 }, { opacity: 1 }]);
      break;
    case 'scrimIn':
    case 'scrimOut': {
      const f = [{ opacity: 0 }, { opacity: 1 }];
      add(q('[data-scrim]', root), part === 'scrimIn' ? f : f.reverse());
      break;
    }
    case 'sheetIn':
      add(paper, [{ opacity: 0 }, { opacity: 1 }]);
      break;
    case 'sheetOut':
      add(paper, [{ opacity: 1 }, { opacity: 0 }]);
      break;
    case 'moveIn':
      if (geo) add(paper, [{ transform: geo.flip }, { transform: geo.held }]);
      // Set down: the shadow in the air gives way to the one on the board.
      add(q('[data-cast]'), [{ opacity: CARRIED_CAST }, { opacity: 1 }]);
      add(q('[data-air]'), [{ opacity: 1 }, { opacity: 0 }]);
      if (geo?.print) add(q('[data-print]'), geo.print);
      break;
    case 'moveOut':
      if (geo) add(paper, [{ transform: geo.held }, { transform: geo.flip }]);
      add(q('[data-cast]'), [{ opacity: 1 }, { opacity: CARRIED_CAST }]);
      add(q('[data-air]'), [{ opacity: 0 }, { opacity: 1 }]);
      if (geo?.print) {
        add(
          q('[data-print]'),
          [...geo.print].reverse().map((k) => ({ transform: k.transform, offset: 1 - Number(k.offset) })),
        );
      }
      break;
    case 'contentIn':
      add(q('[data-content]'), [
        { opacity: 0, transform: 'translate3d(0,6px,0)' },
        { opacity: 1, transform: 'translate3d(0,0,0)' },
      ]);
      add(q('[data-creases]'), [{ opacity: 0 }, { opacity: 1 }]);
      break;
    case 'contentOut':
      add(q('[data-content]'), [{ opacity: 1 }, { opacity: 0 }]);
      add(q('[data-creases]'), [{ opacity: 1 }, { opacity: 0 }]);
      break;
    default: {
      const [verb, h] = part.split(':') as ['open' | 'close', Hinge];
      const dir: Direction = verb === 'open' ? 'unfold' : 'fold';
      const turn = samples().map((p) => ({ transform: hingeTransform(h, hingeAngle(h, dir, p)), offset: p }));
      for (const el of paper.querySelectorAll(`[data-hinge="${h}"]`)) add(el, turn);
      for (const panel of carriedBy(h)) {
        const light = lightFrames(panel, h, dir);
        for (const face of ['in', 'out'] as const) {
          const f = q(`[data-face="${panel}-${face}"]`);
          if (!f) continue;
          add(f.querySelector('[data-shade]'), light[face].shade);
          add(f.querySelector('[data-shine]'), light[face].shine);
        }
      }
      const shadow = samples().map((p) => ({ opacity: castShadow(hingeAngle(h, dir, p)), offset: p }));
      for (const el of paper.querySelectorAll(`[data-cast-on="${h}"]`)) add(el, shadow);
      // Sampled from every fold's angle at that moment, since folds overlap
      // in time: the later step takes over the cast with the earlier fold
      // still in it.
      add(
        q('[data-cast]'),
        samples(32).map((p) => ({ transform: castAt(all, dir, s.delay + p * s.duration), offset: p })),
      );
      if (h === 'right' && geo && geo.held !== 'none') {
        // The sheet slides back to the middle as its right column swings out.
        const k = samples().map((p) => {
          const o = dir === 'unfold' ? clamp01(openProgress(p)) : 1 - smooth(p);
          return { offset: p, transform: geo.held.replace(/^translate3d\(([-\d.]+)px/, (_, x) => `translate3d(${(Number(x) * (1 - o)).toFixed(1)}px`) };
        });
        add(paper, k);
      }
    }
  }
  return out;
}

function run(dir: Direction, box: HTMLElement, root: HTMLElement, mode: FoldMode): Animation[] {
  const paper = root.querySelector<HTMLElement>('[data-sheet]') ?? root;
  const steps = plan(mode, dir);
  let geo: Geometry | null = null;
  const prints: HTMLElement[] = [];
  const printed = mode === 'paper' ? printInside(paper, prints) : null;
  let reprint: ReturnType<typeof setTimeout> | undefined;
  if (mode !== 'fade') {
    geo = geometry(box, paper, mode);
    paper.style.transformOrigin = geo.origin;
  }
  const anims: Animation[] = [];
  const layers = new Set<HTMLElement>();
  // An element may be moved by several steps (the cast, a flap's shading).
  // Only its first move fills backwards; the later ones take over when they
  // start, so the earlier one holds until then.
  const seen = new Set<string>();
  const ids = new Map<Element, number>();
  for (const s of steps) {
    for (const t of targets(s, steps, box, root, paper, geo)) {
      const props = ['transform', 'opacity'].filter((p) => t.frames.some((f) => p in f));
      if (!ids.has(t.el)) ids.set(t.el, ids.size);
      const keys = props.map((p) => `${ids.get(t.el)}:${p}`);
      const first = keys.some((k) => !seen.has(k));
      keys.forEach((k) => seen.add(k));
      if (t.el instanceof HTMLElement && props.includes('transform')) layers.add(t.el);
      anims.push(
        t.el.animate(t.frames, {
          delay: s.delay,
          duration: s.duration,
          easing: s.easing,
          fill: first ? 'both' : 'forwards',
        }),
      );
    }
  }
  // The printed text shows only while the right column is off the left one.
  // Until then no inside is in view, except a hair of each layer at the
  // packet's edges (the folds have thickness): that must be plain paper, not
  // a sliver of a highlighted line.
  const right = steps.find((x) => x.part === (dir === 'unfold' ? 'open:right' : 'close:right'));
  if (right) {
    const shut = dir === 'unfold' ? right.delay : right.delay + right.duration;
    if (dir === 'unfold' && printed) {
      // The sheet is printed as it is mounted, before its log has laid out
      // all its lines: print it again while the text is still hidden. (A
      // timer, not an animation: nothing the move waits for.)
      reprint = setTimeout(() => printed.refresh(), shut - REPRINT_LEAD);
    }
    for (const p of prints) {
      anims.push(
        dir === 'unfold'
          ? p.animate([{ opacity: 0 }, { opacity: 0, offset: shut / (shut + 1) }, { opacity: 1 }], {
              delay: 0,
              duration: shut + 1,
              fill: 'forwards',
            })
          : p.animate([{ opacity: 0 }, { opacity: 0 }], { delay: shut, duration: 1, fill: 'forwards' }),
      );
    }
  }
  // Promote only what moves, only while it moves. (Not opacity: that would
  // flatten the hinges' 3D.)
  for (const el of layers) el.style.willChange = 'transform';
  void done(anims).then(() => {
    for (const el of layers) el.style.willChange = '';
    clearTimeout(reprint);
    printed?.remove();
  });
  if (dir === 'unfold') {
    // Every part of the sheet ends in its own resting style, so hand each
    // element back as soon as its last move ends: it stops being a layer and
    // its text is drawn sharp at full size while the other flaps still open.
    const byEl = new Map<Element, Animation[]>();
    anims.forEach((a) => {
      const el = (a.effect as KeyframeEffect | null)?.target;
      if (el && el !== box && !box.contains(el)) byEl.set(el, [...(byEl.get(el) ?? []), a]);
    });
    for (const [el, list] of byEl) {
      void done(list).then(() => {
        if (list.some((a) => a.playState !== 'finished')) return;
        for (const a of list) a.cancel();
        if (el instanceof HTMLElement) el.style.willChange = '';
      });
    }
  }
  return anims;
}

/** Opens `sheet` (the dialog root) out of `box`. Call right after the sheet is laid out. */
export function unfold(box: HTMLElement, sheet: HTMLElement, mode: FoldMode = modeFor()): Animation[] {
  return run('unfold', box, sheet, mode);
}

/** Folds `sheet` back into `box`. The box becomes visible again as the sheet lands. */
export function fold(box: HTMLElement, sheet: HTMLElement, mode: FoldMode = modeFor()): Animation[] {
  const anims = run('fold', box, sheet, mode);
  delete box.dataset.out; // the boxIn step holds it transparent until the sheet lands
  return anims;
}

/** Resolves when every animation has finished or was cancelled. */
export async function done(anims: Animation[]): Promise<void> {
  await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
}

/** Drops the held end states so the elements show their own styles again. */
export function release(anims: Animation[]): void {
  for (const a of anims) a.cancel();
}
