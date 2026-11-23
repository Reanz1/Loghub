import { describe, expect, it, vi } from 'vitest';
import {
  CARRIED,
  angleAt,
  castAt,
  castShadow,
  FADE_MS,
  HINGE_ORDER,
  MAX_MS,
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

  function build() {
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
      return { finished: Promise.resolve(), cancel: vi.fn() } as unknown as Animation;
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
    expect(cast.map((c) => c.opts.fill)).toEqual(['both', 'forwards', 'forwards', 'forwards']);
    // the box lifts (transform) and goes out (opacity): both fill backwards
    expect(calls.filter((c) => c.el === box).every((c) => c.opts.fill === 'both')).toBe(true);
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
