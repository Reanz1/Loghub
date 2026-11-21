import { describe, expect, it, vi } from 'vitest';
import { FADE_MS, MAX_MS, PANEL_ORDER, fold, modeFor, plan, totalMs, unfold, type FoldMode } from './fold';

const modes: FoldMode[] = ['paper', 'simple', 'fade'];

describe('fold plan', () => {
  it('fits every move in 900 ms', () => {
    for (const m of modes) {
      for (const d of ['unfold', 'fold'] as const) expect(totalMs(plan(m, d))).toBeLessThanOrEqual(MAX_MS);
    }
  });

  it('paper unfold: lift, then travel, then panels one after another, then content', () => {
    const s = plan('paper', 'unfold');
    const at = (p: string) => s.find((x) => x.part === p)!;
    expect(at('lift').delay).toBe(0);
    expect(at('moveIn').delay).toBeGreaterThan(0);
    const panels = PANEL_ORDER.map((p) => at(`open:${p}`));
    expect(panels[0].delay).toBeGreaterThanOrEqual(at('moveIn').delay + at('moveIn').duration);
    for (let i = 1; i < panels.length; i++) expect(panels[i].delay).toBeGreaterThan(panels[i - 1].delay);
    const lastPanel = panels[panels.length - 1];
    expect(at('contentIn').delay).toBeGreaterThanOrEqual(lastPanel.delay + lastPanel.duration - 60);
  });

  it('paper fold closes the panels in reverse and lands the box last', () => {
    const s = plan('paper', 'fold');
    const order = s.filter((x) => x.part.startsWith('close:')).sort((a, b) => a.delay - b.delay);
    expect(order.map((x) => x.part)).toEqual(['close:right', 'close:left', 'close:bottom', 'close:top']);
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
    const panels = ['mid', ...PANEL_ORDER].map((p) => el('div', { 'data-panel': p }, el('i', { 'data-shade': '' })));
    const root = el(
      'dialog',
      {},
      el('div', { 'data-scrim': '' }),
      el('div', { 'data-sheet': '' }, ...panels, el('div', { 'data-print': '' }), el('div', { 'data-content': '' })),
    );
    const calls: { el: Element; opts: KeyframeAnimationOptions }[] = [];
    const animate = vi.fn(function (this: Element, _f: Keyframe[], opts: KeyframeAnimationOptions) {
      calls.push({ el: this, opts });
      return { finished: Promise.resolve(), cancel: vi.fn() } as unknown as Animation;
    });
    Element.prototype.animate = animate as unknown as Element['animate'];
    return { box, root, calls };
  }

  it('animates every panel and its shade in paper mode', () => {
    const { box, root, calls } = build();
    const anims = unfold(box, root, 'paper');
    expect(anims.length).toBe(calls.length);
    for (const p of PANEL_ORDER) {
      const panel = root.querySelector(`[data-panel="${p}"]`)!;
      expect(calls.some((c) => c.el === panel)).toBe(true);
      expect(calls.some((c) => c.el === panel.querySelector('[data-shade]'))).toBe(true);
    }
    for (const c of calls) expect(Number(c.opts.delay) + Number(c.opts.duration)).toBeLessThanOrEqual(MAX_MS);
  });

  it('fade mode touches no panel and no transform', () => {
    const { box, root, calls } = build();
    unfold(box, root, 'fade');
    expect(calls.some((c) => c.el.hasAttribute('data-panel'))).toBe(false);
  });

  it('fold shows the box again', () => {
    const { box, root } = build();
    box.dataset.out = '';
    fold(box, root, 'paper');
    expect(box.dataset.out).toBeUndefined();
  });
});
