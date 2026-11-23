/**
 * Page slides between the views of the shell (Dashboard, the settings pages
 * and the API page), in the sidebar's order.
 *
 * Papercraft ("paper"): a camera dolly along the desk. Every page is a felt
 * board lying on the same desk; navigating moves the camera to the next one.
 * Going down the sidebar the camera moves right, so the boards travel left
 * (going up, the other way). The boards travel as one rigid strip, one board
 * width plus the sidebar column apart, so the desk shows between them. The
 * desk itself, blurred and far below the camera, moves the same way by a
 * tenth of that, so the move has depth. The board leaving frame sinks a
 * little (scale 0.98) and loses some light; the one arriving lands at full
 * size, sharp. The camera eases in, overshoots by a hair and settles.
 * Minimal ("simple"): a 200 ms crossfade with a 20 px nudge, same direction.
 * Reduced motion ("fade"): a 150 ms crossfade, nothing travels.
 *
 * Interruption: a navigation mid-slide reads where every page is (computed
 * style), then retargets them all from there. In paper mode the strip stays
 * rigid: the new board is laid next to the last one in the travel direction
 * (or, if the target is one of the boards still on screen, that board is
 * reused) and the camera carries on to it; every other board ends a whole
 * strip step off screen and is dropped.
 *
 * Like fold.ts: a pure, unit-tested plan (directions, timings, states) and a
 * thin Web Animations runner on transform and opacity only.
 */
import { FADE_MS, modeFor, type FoldMode } from './fold';

export type SlideMode = FoldMode;
export { modeFor };

/** The shell's views in sidebar order. */
export const PAGE_ORDER = ['/', '/settings/sources', '/settings/appearance', '/settings/security', '/connect'] as const;
export type PagePath = (typeof PAGE_ORDER)[number];

/** The view a route shows in the shell: anything that is not one of the pages above is the dashboard. */
export function viewOf(path: string): PagePath {
  return (PAGE_ORDER as readonly string[]).includes(path) ? (path as PagePath) : '/';
}

export const pageIndex = (path: string): number => PAGE_ORDER.indexOf(viewOf(path));

/**
 * 1 when `to` is further down the sidebar than `from` (the camera moves on,
 * content travels left), -1 when it is further up, 0 for the same view.
 */
export function direction(from: string, to: string): -1 | 0 | 1 {
  return Math.sign(pageIndex(to) - pageIndex(from)) as -1 | 0 | 1;
}

/** Where a page is: horizontal offset (px), scale, the dark wash over it, opacity. */
export interface PageState {
  x: number;
  scale: number;
  shade: number;
  opacity: number;
}
export const REST: PageState = { x: 0, scale: 1, shade: 0, opacity: 1 };

export const PAPER_MS = 560;
export const SIMPLE_MS = 200;
export { FADE_MS };
/** Minimal's nudge, px. */
export const NUDGE = 20;
/** Paper: the leaving board sinks to this scale and darkens to this wash. */
export const OUT_SCALE = 0.98;
export const OUT_SHADE = 0.2;
/** Paper: the arriving board starts a touch small and dim and lands crisp. */
export const IN_SCALE = 0.985;
export const IN_SHADE = 0.1;
/** Paper: the desk moves this far per sidebar step, in vw (about a tenth of a board's travel). */
export const DESK_STEP_VW = 11;
/** Room for the board's shadow beyond the viewport edge, px. */
export const SHADOW_ROOM = 48;

const smooth = (p: number) => (p < 0.5 ? 4 * p * p * p : 1 - (-2 * p + 2) ** 3 / 2);
const clamp01 = (p: number) => Math.min(1, Math.max(0, p));

/** How far the camera has travelled (0..1) at time `p` (0..1): soft start, a hair past, soft settle. */
export function dolly(p: number): number {
  p = clamp01(p);
  const k = 0.8;
  const over = 0.006;
  if (p <= k) return (1 + over) * smooth(p / k);
  const r = (p - k) / (1 - k);
  return 1 + over * (1 - r) ** 2 * (1 + 2 * r);
}

/** The dolly curve as a CSS `linear()` easing, `n` even steps. */
export function dollyEasing(n = 40): string {
  const pts = Array.from({ length: n + 1 }, (_, i) => +dolly(i / n).toFixed(4));
  return `linear(${pts.join(', ')})`;
}

const DOLLY_FALLBACK = 'cubic-bezier(.6, 0, .2, 1)';

export interface Timing {
  duration: number;
  easing: string;
  /** Desk travel per sidebar step, vw; 0 for none. */
  deskStep: number;
  /** The active-item tape slides along. */
  marker: boolean;
}

/** Timing for a move. Pure; `linear` tells whether CSS `linear()` easing is available. */
export function timing(mode: SlideMode, linear = true): Timing {
  if (mode === 'fade') return { duration: FADE_MS, easing: 'linear', deskStep: 0, marker: false };
  if (mode === 'simple') return { duration: SIMPLE_MS, easing: 'cubic-bezier(.2, 0, 0, 1)', deskStep: 0, marker: false };
  return { duration: PAPER_MS, easing: linear ? dollyEasing() : DOLLY_FALLBACK, deskStep: DESK_STEP_VW, marker: true };
}

/** Desk offset for a view, vw: the desk sits further left the further down the sidebar the camera is. */
export function deskOffset(mode: SlideMode, path: string): number {
  return mode === 'fade' ? 0 : -pageIndex(path) * DESK_STEP_VW || 0;
}

export interface LivePage {
  id: number;
  path: string;
  state: PageState;
}

export interface Retarget {
  /** A page already on screen that becomes the target again (no new page is made). */
  reuse: number | null;
  /** Start state of the new page (when `reuse` is null). */
  enter: PageState;
  /** End state of every live page. The target ends at REST; every other one is dropped at the end. */
  to: Map<number, PageState>;
}

/**
 * Where everything goes when the shell navigates to `path`. `step` is the
 * paper strip step (a page width plus enough to clear the viewport), px.
 * Pure.
 */
export function retarget(mode: SlideMode, dir: -1 | 0 | 1, step: number, live: LivePage[], path: string): Retarget {
  const d = dir === 0 ? 1 : dir;
  const view = viewOf(path);
  const again = live.find((p) => viewOf(p.path) === view) ?? null;
  const to = new Map<number, PageState>();
  if (mode === 'paper') {
    const xs = live.map((p) => p.state.x);
    const at = again ? again.state.x : d > 0 ? Math.max(0, ...xs) + step : Math.min(0, ...xs) - step;
    const shift = -at;
    for (const p of live) {
      to.set(p.id, p === again ? REST : { x: p.state.x + shift, scale: OUT_SCALE, shade: OUT_SHADE, opacity: 1 });
    }
    return { reuse: again?.id ?? null, enter: { x: at, scale: IN_SCALE, shade: IN_SHADE, opacity: 1 }, to };
  }
  const nudge = mode === 'simple' ? NUDGE : 0;
  for (const p of live) to.set(p.id, p === again ? REST : { x: -d * nudge || 0, scale: 1, shade: 0, opacity: 0 });
  return { reuse: again?.id ?? null, enter: { x: d * nudge || 0, scale: 1, shade: 0, opacity: 0 }, to };
}

// ---------- the runner ----------

const transformOf = (s: PageState) => `translate3d(${s.x.toFixed(1)}px,0px,0px) scale(${s.scale.toFixed(4)})`;

/** Where a page is now, mid-animation or not. */
export function readState(el: HTMLElement): PageState {
  const cs = getComputedStyle(el);
  const m = cs.transform && cs.transform !== 'none' ? new DOMMatrixReadOnly(cs.transform) : null;
  const shade = Number(getComputedStyle(el, '::after').opacity);
  return {
    x: m ? m.m41 : 0,
    scale: m ? Math.hypot(m.a, m.b) : 1,
    shade: Number.isFinite(shade) ? shade : 0,
    opacity: Number(cs.opacity),
  };
}

export const canAnimate = (): boolean => typeof Element !== 'undefined' && typeof Element.prototype.animate === 'function';

const linearSupported = (): boolean => globalThis.CSS?.supports?.('animation-timing-function', 'linear(0, 1)') ?? false;

/** Cancels the page animations on `el` (its own and its wash's). */
export function stop(el: Element): void {
  for (const a of document.getAnimations()) {
    if ((a.effect as KeyframeEffect | null)?.target === el) a.cancel();
  }
}

/** The active-item tape in flight: the link it belongs to and how far above it (px) it started. */
export interface Marker {
  link: HTMLElement;
  dy: number;
  anim: Animation;
}

/**
 * Slides the tape (the `::before` of the current link) from where it is now
 * (the link it was on, or part way along a slide still running) to `to`.
 */
export function slideMarker(prev: Marker | null, from: HTMLElement | null, to: HTMLElement | null, t: Timing): Marker | null {
  let top: number | null = from ? from.getBoundingClientRect().top : null;
  if (prev) {
    const p = prev.anim.playState === 'finished' ? 1 : Number(prev.anim.effect?.getComputedTiming().progress ?? 1);
    top = prev.link.getBoundingClientRect().top + prev.dy * (1 - p);
    prev.anim.cancel();
  }
  if (!to || top === null || !t.marker) return null;
  const dy = top - to.getBoundingClientRect().top;
  if (Math.abs(dy) < 0.5) return null;
  const anim = handBack(
    to.animate([{ translate: `0px ${dy.toFixed(1)}px` }, { translate: '0px 0px' }], {
      duration: t.duration,
      easing: t.easing,
      fill: 'both',
      pseudoElement: '::before',
    }),
  );
  return { link: to, dy, anim };
}

/** Moves `el` from `from` to `to`; returns its animations. The caller removes or rests it afterwards. */
export function move(el: HTMLElement, from: PageState, to: PageState, t: Timing): Animation[] {
  const opts: KeyframeAnimationOptions = { duration: t.duration, easing: t.easing, fill: 'both' };
  const out = [
    el.animate(
      [
        { transform: transformOf(from), opacity: from.opacity },
        { transform: transformOf(to), opacity: to.opacity },
      ],
      opts,
    ),
  ];
  if (from.shade !== 0 || to.shade !== 0) {
    out.push(el.animate([{ opacity: from.shade }, { opacity: to.shade }], { ...opts, pseudoElement: '::after' }));
  }
  return out;
}

/** Moves the desk (the `[data-camera]` layer) to the view's offset; animates only in paper mode. */
export function moveDesk(desk: HTMLElement | null, mode: SlideMode, path: string, t: Timing | null): Animation | null {
  if (!desk) return null;
  const end = `${deskOffset(mode, path)}vw 0px`;
  const now = getComputedStyle(desk).translate;
  for (const a of desk.getAnimations()) a.cancel();
  desk.style.translate = end;
  if (!t || mode !== 'paper' || !now || now === end) return null;
  const from = now === 'none' ? '0px 0px' : now.includes(' ') ? now : `${now} 0px`;
  return handBack(desk.animate([{ translate: from }, { translate: end }], { duration: t.duration, easing: t.easing, fill: 'both' }));
}

/**
 * Fills both ways (so an animation paused at its end, as a test scrubbing
 * frames leaves it, is still found and resumed) and lets go once finished.
 */
function handBack(a: Animation): Animation {
  void a.finished.then(
    () => a.cancel(),
    () => undefined,
  );
  return a;
}

/** The timing for the current mode, with `linear()` where the browser has it. */
export const timingNow = (mode: SlideMode = modeFor()): Timing => timing(mode, linearSupported());

/** Resolves when every animation has finished or was cancelled. */
export async function settled(anims: Animation[]): Promise<void> {
  await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
}
