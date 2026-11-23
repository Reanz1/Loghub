import { describe, expect, it, vi } from 'vitest';
import {
  CARRIED,
  CARRIED_CAST,
  angleAt,
  castAt,
  castShadow,
  FADE_MS,
  HINGE_ORDER,
  MAX_MS,
  REPRINT_LEAD,
  faceLight,
  fold,
  hingeAngle,
  lightFrames,
  modeFor,
  openProgress,
  plan,
  reach,
  totalMs,
  unfold,
  type FoldMode,
  type PanelId,
} from './fold';

const modes: FoldMode[] = ['paper', 'simple', 'fade'];

describe('fold plan', () => {
  it('fits every move in 1100 ms', () => {
    for (const m of modes) {
      for (const d of ['unfold', 'fold'] as const) expect(totalMs(plan(m, d))).toBeLessThanOrEqual(MAX_MS);
    }
  });

  it('paper unfold: lift, then travel, then the rows, then the column, then content', () => {
    const s = plan('paper', 'unfold');
    const at = (p: string) => s.find((x) => x.part === p)!;
    expect(at('lift').delay).toBe(0);
    expect(at('moveIn').delay).toBeGreaterThan(0);
    const [top, bottom, right] = HINGE_ORDER.map((h) => at(`open:${h}`));
    // The packet has nearly arrived before the first flap opens.
    expect(top.delay).toBeGreaterThanOrEqual(at('moveIn').delay + at('moveIn').duration - 30);
    expect(bottom.delay).toBeGreaterThan(top.delay);
    // The column swings as one piece: only once both rows have (all but) settled.
    expect(right.delay).toBeGreaterThanOrEqual(top.delay + top.duration);
    expect(right.delay).toBeGreaterThanOrEqual(bottom.delay + bottom.duration - 30);
    expect(at('contentIn').delay).toBeGreaterThanOrEqual(right.delay + right.duration - 60);
  });

  it('paper fold closes the column first, then the rows, and lands the box last', () => {
    const s = plan('paper', 'fold');
    const order = s.filter((x) => x.part.startsWith('close:')).sort((a, b) => a.delay - b.delay);
    expect(order.map((x) => x.part)).toEqual(['close:right', 'close:bottom', 'close:top']);
    const right = order[0];
    expect(order[1].delay).toBeGreaterThanOrEqual(right.delay + right.duration - 40);
    expect(s.at(-1)!.part).toBe('drop');
  });

  it('reduced motion is a 150 ms fade with no travel or rotation', () => {
    for (const d of ['unfold', 'fold'] as const) {
      const s = plan('fade', d);
      expect(totalMs(s)).toBe(FADE_MS);
      expect(s.some((x) => /move|open:|close:|lift|drop/.test(x.part))).toBe(false);
    }
  });

  it('minimal expands without rotating panels', () => {
    expect(plan('simple', 'unfold').some((x) => x.part.startsWith('open:'))).toBe(false);
  });

  it('opens each fold from folded to flat with a small springy overshoot', () => {
    for (const h of HINGE_ORDER) {
      const a = (p: number) => hingeAngle(h, 'unfold', p);
      expect(Math.abs(a(0))).toBe(180);
      expect(a(1)).toBeCloseTo(0, 6);
      const path = Array.from({ length: 101 }, (_, i) => a(i / 100));
      const past = path.filter((x) => Math.sign(x) === -Math.sign(a(0)) && Math.abs(x) > 0.5);
      expect(past.length).toBeGreaterThan(0);
      expect(Math.max(...path.map(Math.abs).slice(80))).toBeLessThan(9);
      // Folding back never swings through the layers below.
      const back = Array.from({ length: 101 }, (_, i) => hingeAngle(h, 'fold', i / 100));
      expect(back[0]).toBeCloseTo(0, 6);
      expect(Math.abs(back[100])).toBe(180);
      for (let i = 1; i < back.length; i++) expect(Math.abs(back[i])).toBeGreaterThanOrEqual(Math.abs(back[i - 1]));
    }
    expect(openProgress(0)).toBe(0);
    expect(openProgress(1)).toBeCloseTo(1, 9);
  });

  it('shades a flap by its angle to the top-left light, and not at all once flat', () => {
    expect(faceLight([0, 0, 1])).toEqual({ shade: 0, shine: 0 });
    // turned towards the light (up and left): paler; away: darker
    expect(faceLight([-0.5, -0.5, 0.707]).shine).toBeGreaterThan(0);
    expect(faceLight([0.6, 0.6, 0.5]).shade).toBeGreaterThan(0.2);
    for (const panel of Object.keys(CARRIED) as PanelId[]) {
      for (const h of HINGE_ORDER) {
        const { row, col } = CARRIED[panel];
        if (row !== h && col !== h) continue;
        const f = lightFrames(panel, h, 'unfold');
        // the visible inside of a panel ends flat and unshaded
        if (h === 'right' || !col) {
          expect(f.in.shade.at(-1)!.opacity).toBe(0);
          expect(f.in.shine.at(-1)!.opacity).toBe(0);
        }
      }
    }
  });

  it('a fold throws its shadow only while it stands over the paper', () => {
    expect(castShadow(0)).toBe(0);
    expect(castShadow(-180)).toBeCloseTo(0, 6);
    expect(castShadow(90)).toBeGreaterThan(castShadow(30));
    expect(castShadow(-90)).toBe(castShadow(90));
  });

  it('picks the mode from data-style and data-motion', () => {
    const el = document.createElement('div');
    expect(modeFor(el)).toBe('paper');
    el.dataset.style = 'minimal';
    expect(modeFor(el)).toBe('simple');
    el.dataset.motion = 'reduce';
    expect(modeFor(el)).toBe('fade');
  });
});

describe('unfold and fold', () => {
  const el = (tag: string, attrs: Record<string, string> = {}, ...kids: Element[]) => {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    e.append(...kids);
    return e;
  };

  function build(finished: Promise<unknown> = Promise.resolve()) {
    const box = el('button', {}, el('span', { 'data-front': '' }), el('span', { 'data-lift-shadow': '' }));
    const face = (id: string) => el('div', { 'data-face': id }, el('i', { 'data-shade': '' }), el('i', { 'data-shine': '' }));
    const leaf = (p: PanelId) => el('div', p === 'l1' ? { 'data-base': '' } : {}, face(`${p}-in`), face(`${p}-out`));
    const col = (p: PanelId) => el('div', { 'data-hinge': 'right' }, leaf(p));
    const root = el(
      'dialog',
      {},
      el('div', { 'data-scrim': '' }),
      el(
        'div',
        { 'data-sheet': '' },
        el('div', { 'data-cast': '' }),
        el('div', { 'data-air': '' }),
        leaf('l1'),
        col('r1'),
        el('div', { 'data-hinge': 'top' }, leaf('l0'), col('r0')),
        el('div', { 'data-hinge': 'bottom' }, leaf('l2'), col('r2')),
        el('div', { 'data-print': '' }),
        el('div', { 'data-creases': '' }),
        el('div', { 'data-content': '' }),
      ),
    );
    const calls: { el: Element; opts: KeyframeAnimationOptions; frames: Keyframe[] }[] = [];
    const animate = vi.fn(function (this: Element, frames: Keyframe[], opts: KeyframeAnimationOptions) {
      calls.push({ el: this, opts, frames });
      return { finished, cancel: vi.fn() } as unknown as Animation;
    });
    Element.prototype.animate = animate as unknown as Element['animate'];
    return { box, root, calls };
  }

  it('turns every hinge and shades every moving face in paper mode', () => {
    const { box, root, calls } = build();
    const anims = unfold(box, root, 'paper');
    expect(anims.length).toBe(calls.length);
    const hinges = [...root.querySelectorAll('[data-hinge]')];
    expect(hinges.length).toBe(5);
    for (const h of hinges) expect(calls.some((c) => c.el === h)).toBe(true);
    for (const p of ['l0', 'r0', 'r1', 'l2', 'r2']) {
      for (const side of ['in', 'out']) {
        const f = root.querySelector(`[data-face="${p}-${side}"]`)!;
        expect(calls.some((c) => c.el === f.querySelector('[data-shade]'))).toBe(true);
        expect(calls.some((c) => c.el === f.querySelector('[data-shine]'))).toBe(true);
      }
    }
    // the base never moves
    expect(calls.some((c) => c.el.hasAttribute('data-base'))).toBe(false);
    for (const c of calls) expect(Number(c.opts.delay) + Number(c.opts.duration)).toBeLessThanOrEqual(MAX_MS);
    // only transform and opacity are animated
    for (const c of calls) {
      for (const f of c.frames) {
        expect(Object.keys(f).filter((k) => k !== 'offset').every((k) => k === 'transform' || k === 'opacity')).toBe(true);
      }
    }
  });

  it('lets later moves of one element take over without filling backwards', () => {
    const { box, root, calls } = build();
    unfold(box, root, 'paper');
    const cast = calls.filter((c) => c.el.hasAttribute('data-cast'));
    expect(cast.length).toBe(4);
    // its strength while carried (opacity), then its shape as the folds open (transform)
    expect(cast.map((c) => c.opts.fill)).toEqual(['both', 'both', 'forwards', 'forwards']);
    // the box lifts (transform) and goes out (opacity): both fill backwards
    expect(calls.filter((c) => c.el === box).every((c) => c.opts.fill === 'both')).toBe(true);
  });

  it('the shadow never moves against the paper while the folded sheet travels', () => {
    for (const dir of ['unfold', 'fold'] as const) {
      const { box, root, calls } = build();
      (dir === 'unfold' ? unfold : fold)(box, root, 'paper');
      const steps = plan('paper', dir);
      const move = steps.find((x) => x.part === (dir === 'unfold' ? 'moveIn' : 'moveOut'))!;
      type Call = (typeof calls)[number];
      const start = (c: Call) => Number(c.opts.delay);
      const end = (c: Call) => start(c) + Number(c.opts.duration);
      const during = (c: Call) => start(c) < move.delay + move.duration && end(c) > move.delay;
      const ends = (c: Call) => [c.frames[0].opacity, c.frames.at(-1)!.opacity];
      const cast = calls.filter((c) => c.el.hasAttribute('data-cast'));
      const air = calls.filter((c) => c.el.hasAttribute('data-air'));

      // the shadow in the air only changes strength, once, with the move
      expect(air).toHaveLength(1);
      expect(air[0].opts).toMatchObject({ delay: move.delay, duration: move.duration, fill: 'both' });
      expect(air[0].frames.every((f) => !('transform' in f))).toBe(true);
      expect(ends(air[0])).toEqual(dir === 'unfold' ? [1, 0] : [0, 1]);

      // so does the shadow on the board: it hands over to the one in the air
      const fades = cast.filter((c) => during(c) && c.frames.some((f) => 'opacity' in f));
      expect(fades).toHaveLength(1);
      expect(fades[0].frames.every((f) => !('transform' in f))).toBe(true);
      expect(ends(fades[0])).toEqual(dir === 'unfold' ? [CARRIED_CAST, 1] : [1, CARRIED_CAST]);

      // its shape is only ever what the hinges give at that moment: the open part of the sheet
      const shaped = cast.filter((c) => c.frames.some((f) => 'transform' in f));
      expect(shaped).toHaveLength(HINGE_ORDER.length);
      for (const c of shaped) {
        for (const f of c.frames) {
          expect(f.transform).toBe(castAt(steps, dir, start(c) + Number(f.offset) * Number(c.opts.duration)));
        }
      }
      // and while no fold is turning, that shape holds still under the travelling packet
      const hinges = steps.filter((x) => /^(open|close):/.test(x.part));
      const [from, to] =
        dir === 'unfold'
          ? [move.delay, Math.min(...hinges.map((x) => x.delay))]
          : [Math.max(...hinges.map((x) => x.delay + x.duration)), move.delay + move.duration];
      expect(to).toBeGreaterThan(from);
      for (let i = 0; i <= 10; i++) expect(castAt(steps, dir, from + ((to - from) * i) / 10)).toBe(castAt(steps, dir, from));
    }
  });

  it('shows the printed text only while the right column is off the left one', () => {
    for (const dir of ['unfold', 'fold'] as const) {
      const { box, root, calls } = build();
      (dir === 'unfold' ? unfold : fold)(box, root, 'paper');
      const right = plan('paper', dir).find((x) => x.part === `${dir === 'unfold' ? 'open' : 'close'}:right`)!;
      const prints = calls.filter((c) => c.el.classList.contains('inside-print'));
      expect(prints).toHaveLength(6);
      for (const c of prints) {
        // hidden from the start of an unfold until the column lifts; hidden again the moment it is back down
        const hidden = c.frames.filter((f) => f.opacity === 0);
        if (dir === 'unfold') {
          expect(c.opts).toMatchObject({ delay: 0, duration: right.delay + 1 });
          expect(hidden).toHaveLength(2);
          expect(Number(hidden[1].offset) * (right.delay + 1)).toBeCloseTo(right.delay, 6);
          expect(c.frames.at(-1)!.opacity).toBe(1);
        } else {
          expect(c.opts).toMatchObject({ delay: right.delay + right.duration, fill: 'forwards' });
          expect(hidden).toHaveLength(c.frames.length);
        }
      }
    }
  });

  it('prints the text again just before it shows, and never once the move is over', async () => {
    vi.useFakeTimers();
    try {
      const settle = async () => {
        for (let i = 0; i < 10; i++) await Promise.resolve();
      };
      const right = plan('paper', 'unfold').find((x) => x.part === 'open:right')!;
      const texts = (root: Element) => [...root.querySelectorAll('.inside-print')].map((p) => p.textContent);
      let finish = () => {};
      const { box, root } = build(new Promise<void>((ok) => (finish = ok)));
      const content = root.querySelector('[data-content]')!;
      content.textContent = 'first';
      unfold(box, root, 'paper');
      expect(texts(root)).toEqual(Array(6).fill('first'));
      // lines that arrive while the packet travels are on the print when it shows
      content.textContent = 'second';
      vi.advanceTimersByTime(right.delay - REPRINT_LEAD - 1);
      expect(texts(root)).toEqual(Array(6).fill('first'));
      vi.advanceTimersByTime(1);
      expect(texts(root)).toEqual(Array(6).fill('second'));
      finish();
      await settle();
      expect(texts(root)).toEqual([]);

      // over before the reprint is due (closed mid-unfold): nothing is printed afterwards
      const early = build();
      const page = early.root.querySelector('[data-content]')!;
      const copies = vi.spyOn(page, 'cloneNode');
      unfold(early.box, early.root, 'paper');
      expect(copies).toHaveBeenCalledTimes(6);
      await settle();
      vi.advanceTimersByTime(MAX_MS);
      expect(copies).toHaveBeenCalledTimes(6);
      expect(texts(early.root)).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('fade mode touches no panel and no transform', () => {
    const { box, root, calls } = build();
    unfold(box, root, 'fade');
    expect(calls.some((c) => c.el.hasAttribute('data-hinge') || c.el.closest('[data-face]'))).toBe(false);
  });

  it('fold shows the box again', () => {
    const { box, root } = build();
    box.dataset.out = '';
    fold(box, root, 'paper');
    expect(box.dataset.out).toBeUndefined();
  });
});

describe('the sheet shadow follows the paper', () => {
  it('reach is 0 while a fold lies over or stands up, 1 flat', () => {
    expect(reach(-180)).toBe(0);
    expect(reach(-90)).toBe(0);
    expect(reach(0)).toBe(1);
    expect(reach(-45)).toBeCloseTo(Math.SQRT1_2, 3);
  });

  it('only grows once a fold has passed upright', () => {
    for (const dir of ['unfold', 'fold'] as const) {
      const steps = plan('paper', dir);
      for (const h of HINGE_ORDER) {
        const s = steps.find((x) => x.part === `${dir === 'unfold' ? 'open' : 'close'}:${h}`)!;
        for (let i = 0; i <= 20; i++) {
          const t = s.delay + (i / 20) * s.duration;
          const a = angleAt(steps, dir, h, t);
          const r = reach(a);
          if (Math.abs(a) >= 90) expect(r).toBe(0);
          else expect(r).toBeGreaterThan(0);
        }
      }
    }
  });

  it('starts shut and ends with the whole sheet on unfold, and the reverse', () => {
    const un = plan('paper', 'unfold');
    const fo = plan('paper', 'fold');
    const shut = 'translate3d(6px,10px,0px) translate(0%,33.333%) scale(0.5000,0.3333)';
    const full = 'translate3d(6px,10px,0px) translate(0%,0.000%) scale(1.0000,1.0000)';
    expect(castAt(un, 'unfold', 0)).toBe(shut);
    expect(castAt(un, 'unfold', totalMs(un))).toBe(full);
    expect(castAt(fo, 'fold', 0)).toBe(full);
    expect(castAt(fo, 'fold', totalMs(fo))).toBe(shut);
  });

  it('the shadow never runs ahead of a fold early in its turn', () => {
    const un = plan('paper', 'unfold');
    const s = un.find((x) => x.part === 'open:bottom')!;
    // A fifth into its turn the bottom row still stands over the panel.
    expect(reach(angleAt(un, 'unfold', 'bottom', s.delay + s.duration / 5))).toBe(0);
  });
});
