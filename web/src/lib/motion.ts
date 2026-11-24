/**
 * What the motion code shares (the sheet, the guest tray, the page slides and
 * the pinned notes): the mode, the easings, the curve helpers, and the small
 * Web Animations helpers. No imports: every module of the motion code may
 * use it.
 */

export type Mode = 'paper' | 'simple' | 'fade';

export const FADE_MS = 150;

export const EASE_MOVE = 'cubic-bezier(.45,0,.2,1)';
export const EASE_OUT = 'cubic-bezier(.2,0,0,1)';

/** Mode from the root element's `data-style` and `data-motion`. */
export function modeFor(root: HTMLElement | undefined = globalThis.document?.documentElement): Mode {
  if (root?.dataset.motion === 'reduce') return 'fade';
  return root?.dataset.style === 'minimal' ? 'simple' : 'paper';
}

export const clamp01 = (p: number) => Math.min(1, Math.max(0, p));
export const smooth = (p: number) => (p < 0.5 ? 4 * p * p * p : 1 - (-2 * p + 2) ** 3 / 2);

const SAMPLES = 16;
/** `n` even steps from 0 to 1 (n + 1 points). */
export const samples = (n = SAMPLES) => Array.from({ length: n + 1 }, (_, i) => i / n);

/** When the last step of a plan ends. */
export const totalMs = (steps: { delay: number; duration: number }[]): number =>
  steps.reduce((m, s) => Math.max(m, s.delay + s.duration), 0);

export const canAnimate = (): boolean => typeof Element !== 'undefined' && typeof Element.prototype.animate === 'function';

/** The matrix of a computed `transform`, or null for none. */
export const matrixOf = (transform: string): DOMMatrixReadOnly | null =>
  transform && transform !== 'none' ? new DOMMatrixReadOnly(transform) : null;

/** Resolves when every animation has finished or was cancelled. */
export async function settled(anims: Animation[]): Promise<void> {
  await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
}

/** Drops the held end states so the elements show their own styles again. */
export function release(anims: Animation[]): void {
  for (const a of anims) a.cancel();
}
