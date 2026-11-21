/**
 * Fold and unfold choreography for a log box and its full sheet.
 *
 * Papercraft ("paper"): the box lifts (its shadow grows), the sheet takes its
 * place and travels to the centre (FLIP), then the folded panels rotate open
 * along their creases one after another, each leaving the shade it had while
 * folded, and the content settles in. Folding plays it back. Minimal
 * ("simple"): the sheet grows out of the box. Reduced motion ("fade"): a
 * 150 ms fade, nothing travels.
 *
 * Everything is created at once with delays, so the whole move is a fixed
 * list of Web Animations on transform and opacity only.
 *
 * Markup the functions expect inside the sheet root (the dialog):
 *   [data-scrim]                    dims the board
 *   [data-sheet]                    the paper that travels
 *     [data-panel="mid|top|bottom|left|right"], each with an optional [data-shade]
 *     [data-content]                text and controls, shown once open
 * and inside the box: [data-front] (the panel the sheet grows from) and an
 * optional [data-lift-shadow].
 */

export type FoldMode = 'paper' | 'simple' | 'fade';
export type Direction = 'unfold' | 'fold';
export type Panel = 'top' | 'bottom' | 'left' | 'right';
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
  | `open:${Panel}`
  | `close:${Panel}`
  | 'contentIn'
  | 'contentOut'
  | 'printIn'
  | 'printOut';

export interface Step {
  part: Part;
  delay: number;
  duration: number;
  easing: string;
}

export const MAX_MS = 900;
export const FADE_MS = 150;
/** Order the panels open in; folding closes them in reverse. */
export const PANEL_ORDER: readonly Panel[] = ['top', 'bottom', 'left', 'right'];

const EASE_LIFT = 'cubic-bezier(.2,.7,.3,1)';
const EASE_MOVE = 'cubic-bezier(.45,0,.2,1)';
const EASE_PANEL = 'cubic-bezier(.33,.6,.25,1)';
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
  if (dir === 'unfold') {
    return [
      step('lift', 0, 140, EASE_LIFT),
      step('scrimIn', 120, 300),
      step('sheetIn', 120, 120),
      step('moveIn', 120, 280, EASE_MOVE),
      step('boxOut', 240, 1, 'linear'),
      ...PANEL_ORDER.map((p, i) => step(`open:${p}`, 400 + i * 75, 190, EASE_PANEL)),
      step('printOut', 700, 90),
      step('contentIn', 780, 120),
    ];
  }
  return [
    step('contentOut', 0, 100),
    step('printIn', 60, 100),
    ...[...PANEL_ORDER].reverse().map((p, i) => step(`close:${p}`, 60 + i * 70, 170, EASE_PANEL)),
    step('moveOut', 440, 280, EASE_MOVE),
    step('scrimOut', 440, 280),
    step('sheetOut', 660, 60),
    step('boxIn', 660, 1, 'linear'),
    step('drop', 720, 140, EASE_LIFT),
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

// Folded angle of each panel about its crease. Folded, the sheet is the box:
// the top panel stands back as the lid and the right one as the side face
// (both turned 90° away from the camera, so the perspective shows them the way
// the folded box does), while bottom and left lie folded flat behind the
// front, hidden by backface-visibility until they swing round.
const FOLDED: Record<Panel, string> = {
  top: 'rotateX(90deg)',
  right: 'rotateY(90deg)',
  bottom: 'rotateX(-180deg)',
  left: 'rotateY(-180deg)',
};
const SETTLE: Record<Panel, string> = {
  top: 'rotateX(-5deg)',
  right: 'rotateY(-5deg)',
  bottom: 'rotateX(5deg)',
  left: 'rotateY(5deg)',
};
// Shade on each panel as it opens (folded, half way, flat), from the top-left
// key light: the lid faces the light, the side and the hidden flaps face away,
// and each darkens as it turns edge-on before it lies flat in the light.
const SHADE: Record<Panel, [number, number, number]> = {
  top: [0.04, 0.32, 0],
  right: [0.42, 0.58, 0],
  bottom: [0.6, 0.42, 0],
  left: [0.6, 0.34, 0],
};
const CAST_LIFTED = 'translate3d(40px,60px,0) scale(1.04)';
// Same as the resting transform of .sheet-cast in app.css, so handing the
// element back after the move changes nothing on screen.
const CAST_DOWN = 'translate3d(6px, 10px, 0)';
const FLAT = 'rotateX(0deg) rotateY(0deg)';
const LIFTED = 'translate3d(0,-6px,0) scale(1.025)';
const REST = 'translate3d(0,0,0) scale(1)';

interface Geometry {
  /** Sheet transform that lays its middle panel exactly over the box front. */
  flip: string;
  origin: string;
}

/**
 * In paper mode the middle panel lands on the box front, and the box's print
 * is laid on it at the box's own size, scaled up to fill it; otherwise the
 * whole sheet lands on the box.
 */
function geometry(box: HTMLElement, paper: HTMLElement, mode: FoldMode): Geometry {
  const target = (box.querySelector<HTMLElement>('[data-front]') ?? box).getBoundingClientRect();
  const midEl = mode === 'paper' ? paper.querySelector<HTMLElement>('[data-panel="mid"]') : null;
  const mid = (midEl ?? paper).getBoundingClientRect();
  const print = paper.querySelector<HTMLElement>('[data-print]');
  if (print && mode === 'paper' && target.width > 0) {
    const k = mid.width / target.width;
    print.style.width = `${target.width}px`;
    print.style.height = `${mid.height / k}px`;
    print.style.transform = `scale(${k.toFixed(4)})`;
  }
  const sheet = paper.getBoundingClientRect();
  const mcx = mid.left + mid.width / 2;
  const mcy = mid.top + mid.height / 2;
  const sx = target.width / Math.max(1, mid.width);
  const sy = target.height / Math.max(1, mid.height);
  const tx = target.left + target.width / 2 - mcx;
  const ty = target.top + target.height / 2 - mcy;
  return {
    flip: `translate3d(${tx.toFixed(1)}px,${ty.toFixed(1)}px,0) scale(${sx.toFixed(4)},${sy.toFixed(4)})`,
    origin: `${(mcx - sheet.left).toFixed(1)}px ${(mcy - sheet.top).toFixed(1)}px`,
  };
}

type Target = { el: Element; frames: Keyframe[] };

function targets(part: Part, box: HTMLElement, root: HTMLElement, paper: HTMLElement, geo: Geometry | null): Target[] {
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
      if (geo) add(paper, [{ transform: geo.flip }, { transform: 'none' }]);
      add(q('[data-cast]'), [{ transform: CAST_LIFTED }, { transform: CAST_DOWN }]);
      break;
    case 'moveOut':
      if (geo) add(paper, [{ transform: 'none' }, { transform: geo.flip }]);
      add(q('[data-cast]'), [{ transform: CAST_DOWN }, { transform: CAST_LIFTED }]);
      break;
    case 'printIn':
      add(q('[data-print]'), [{ opacity: 0 }, { opacity: 1 }]);
      break;
    case 'printOut':
      add(q('[data-print]'), [{ opacity: 1 }, { opacity: 0 }]);
      break;
    case 'contentIn':
      add(q('[data-content]'), [
        { opacity: 0, transform: 'translate3d(0,6px,0)' },
        { opacity: 1, transform: 'translate3d(0,0,0)' },
      ]);
      break;
    case 'contentOut':
      add(q('[data-content]'), [{ opacity: 1 }, { opacity: 0 }]);
      break;
    default: {
      const [verb, p] = part.split(':') as ['open' | 'close', Panel];
      const panel = q(`[data-panel="${p}"]`);
      const opening = [
        { transform: FOLDED[p], offset: 0 },
        { transform: SETTLE[p], offset: 0.82 },
        { transform: FLAT, offset: 1 },
      ];
      const closing = [{ transform: FLAT }, { transform: FOLDED[p] }];
      add(panel, verb === 'open' ? opening : closing);
      const shade = panel?.querySelector('[data-shade]') ?? null;
      const [folded, half, flat] = SHADE[p];
      const s = [{ opacity: folded }, { opacity: half, offset: 0.5 }, { opacity: flat }];
      add(shade, verb === 'open' ? s : [...s].reverse().map((f, i) => (i === 1 ? f : { opacity: f.opacity })));
    }
  }
  return out;
}

function run(dir: Direction, box: HTMLElement, root: HTMLElement, mode: FoldMode): Animation[] {
  const paper = root.querySelector<HTMLElement>('[data-sheet]') ?? root;
  const steps = plan(mode, dir);
  let geo: Geometry | null = null;
  if (mode !== 'fade') {
    geo = geometry(box, paper, mode);
    paper.style.transformOrigin = geo.origin;
  }
  const anims: Animation[] = [];
  const layers = new Set<HTMLElement>();
  for (const s of steps) {
    for (const t of targets(s.part, box, root, paper, geo)) {
      if (t.el instanceof HTMLElement && t.frames.some((f) => 'transform' in f)) layers.add(t.el);
      anims.push(
        t.el.animate(t.frames, {
          delay: s.delay,
          duration: s.duration,
          easing: s.easing,
          fill: 'both',
        }),
      );
    }
  }
  // Promote only what moves, only while it moves.
  for (const el of layers) el.style.willChange = 'transform, opacity';
  void done(anims).then(() => {
    for (const el of layers) el.style.willChange = '';
  });
  if (dir === 'unfold') {
    // Every part of the sheet ends in its own resting style, so hand each
    // element back as soon as its last move ends: it stops being a layer and
    // its text is drawn sharp at full size while the other panels still open.
    const byEl = new Map<Element, Animation[]>();
    anims.forEach((a) => {
      const el = (a.effect as KeyframeEffect | null)?.target;
      if (el && el !== box && !box.contains(el)) byEl.set(el, [...(byEl.get(el) ?? []), a]);
    });
    for (const [el, list] of byEl) {
      // Not the box print: it ends hidden, which is not its resting style.
      const endsHidden = list.some((a) => {
        const kf = (a.effect as KeyframeEffect).getKeyframes();
        return Number(kf[kf.length - 1]?.opacity ?? 1) === 0;
      });
      if (endsHidden) continue;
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
