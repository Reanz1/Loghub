/**
 * The text printed on the panels while the sheet moves (see fold.ts): the
 * copies in each panel's inside face and when they show.
 */
import type { Direction } from './foldPlan';

/** How long before the printed text first shows it is taken again, in ms. */
export const REPRINT_LEAD = 130;

/** The text printed on the panels: taken again with `refresh`, taken off with `remove`. */
export interface Prints {
  els: HTMLElement[];
  refresh(): void;
  remove(): void;
}

/**
 * Prints the sheet's text on the inside of every panel, each panel showing
 * its own part, so the words fold with the paper instead of floating flat
 * over it. Call while the sheet lies flat (the panels are measured once).
 */
export function printInside(paper: HTMLElement): Prints {
  const content = paper.querySelector<HTMLElement>('[data-content]');
  if (!content) return { els: [], refresh() {}, remove() {} };
  const c = content.getBoundingClientRect();
  const els: HTMLElement[] = [];
  const slots: { print: HTMLElement; left: string; top: string }[] = [];
  for (const face of paper.querySelectorAll<HTMLElement>('[data-face$="-in"]')) {
    const f = face.getBoundingClientRect();
    const print = document.createElement('div');
    print.className = 'inside-print';
    print.setAttribute('aria-hidden', 'true');
    print.inert = true;
    face.prepend(print);
    slots.push({ print, left: `${(c.left - f.left).toFixed(1)}px`, top: `${(c.top - f.top).toFixed(1)}px` });
    els.push(print);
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
  return { els, refresh, remove: () => slots.forEach((slot) => slot.print.remove()) };
}

/**
 * The printed text shows only while the right column is off the left one.
 * Until then no inside is in view, except a hair of each layer at the
 * packet's edges (the folds have thickness): that must be plain paper, not
 * a sliver of a highlighted line. `shutAt` is when the column lets go (or
 * closes over it); the animations and the timer are the caller's to hold and clear.
 */
export function showPrints(
  printed: Prints | null,
  dir: Direction,
  shutAt: number,
): { anims: Animation[]; timer?: ReturnType<typeof setTimeout> } {
  const anims: Animation[] = [];
  let timer: ReturnType<typeof setTimeout> | undefined;
  if (dir === 'unfold' && printed) {
    // The sheet is printed as it is mounted, before its log has laid out
    // all its lines: print it again while the text is still hidden. (A
    // timer, not an animation: nothing the move waits for.)
    timer = setTimeout(() => printed.refresh(), shutAt - REPRINT_LEAD);
  }
  for (const p of printed?.els ?? []) {
    anims.push(
      dir === 'unfold'
        ? p.animate([{ opacity: 0 }, { opacity: 0, offset: shutAt / (shutAt + 1) }, { opacity: 1 }], {
            delay: 0,
            duration: shutAt + 1,
            fill: 'forwards',
          })
        : p.animate([{ opacity: 0 }, { opacity: 0 }], { delay: shutAt, duration: 1, fill: 'forwards' }),
    );
  }
  return { anims, timer };
}
