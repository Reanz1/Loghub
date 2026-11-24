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
import {
  CARRIED_CAST,
  carriedBy,
  castAt,
  castShadow,
  columnShutAt,
  hingeAngle,
  hingeTransform,
  lightFrames,
  openProgress,
  plan,
  type Direction,
  type Hinge,
  type Step,
} from './foldPlan';
import { printInside, showPrints } from './foldPrint';
import { clamp01, modeFor, samples, settled as done, smooth, type Mode } from './motion';

export type FoldMode = Mode;
export * from './foldPlan';
export { REPRINT_LEAD } from './foldPrint';
export { FADE_MS, modeFor, totalMs, settled as done, release } from './motion';

const LIFT_SCALE = 1.025;
const LIFT_Y = -6;
const LIFTED = `translate3d(0,${LIFT_Y}px,0) scale(${LIFT_SCALE})`;
const REST = 'translate3d(0,0,0) scale(1)';

/** The sheet's transform at rest `x` px right of the middle. Same function list as the flip, so the two interpolate function by function. */
const heldAt = (x: number) => `translate3d(${x.toFixed(1)}px,0px,0) rotate(0deg) scale(1,1)`;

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
  /** The sheet's x in `held`, px, to a tenth (0 when not paper). */
  shift: number;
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
  const shift = Number((mode === 'paper' ? sheet.width / 4 : 0).toFixed(1));
  return {
    held: mode === 'paper' ? heldAt(shift) : 'none',
    shift,
    flip:
      `translate3d(${(cx - mcx).toFixed(1)}px,${(cy - mcy).toFixed(1)}px,0) ` +
      `rotate(${tilt.toFixed(3)}deg) scale(${sx.toFixed(4)},${sy.toFixed(4)})`,
    origin: `${(mcx - sheet.left).toFixed(1)}px ${(mcy - sheet.top).toFixed(1)}px`,
    print,
  };
}

type Target = { el: Element; frames: Keyframe[] };

function targets(
  s: Step,
  all: Step[],
  box: HTMLElement,
  root: HTMLElement,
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
          return { offset: p, transform: heldAt(geo.shift * (1 - o)) };
        });
        add(paper, k);
      }
    }
  }
  return out;
}

/**
 * An unfolded sheet ends in its own resting style, so hand each element back
 * as soon as its last move ends: it stops being a layer and its text is drawn
 * sharp at full size while the other flaps still open.
 */
function handBackEach(anims: Animation[], box: HTMLElement): void {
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

function run(dir: Direction, box: HTMLElement, root: HTMLElement, mode: FoldMode): Animation[] {
  const paper = root.querySelector<HTMLElement>('[data-sheet]') ?? root;
  const steps = plan(mode, dir);
  let geo: Geometry | null = null;
  const printed = mode === 'paper' ? printInside(paper) : null;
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
  const shut = columnShutAt(steps, dir);
  if (shut !== null) {
    const shown = showPrints(printed, dir, shut);
    reprint = shown.timer;
    anims.push(...shown.anims);
  }
  // Promote only what moves, only while it moves. (Not opacity: that would
  // flatten the hinges' 3D.)
  for (const el of layers) el.style.willChange = 'transform';
  void done(anims).then(() => {
    for (const el of layers) el.style.willChange = '';
    clearTimeout(reprint);
    printed?.remove();
  });
  if (dir === 'unfold') handBackEach(anims, box);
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
