import { afterEach, describe, expect, it } from 'vitest';
import { FADE_MS } from './fold';
import { UNPIN_MS, lookOf, unpin } from './pinned';

describe('lookOf', () => {
  it('is stable per key and varies between keys', () => {
    expect(lookOf('pve1/101')).toEqual(lookOf('pve1/101'));
    const looks = ['a', 'b', 'c', 'd', 'e', 'f'].map(lookOf);
    expect(new Set(looks.map((l) => l.note)).size).toBeGreaterThan(3);
  });
  it('keeps every note crooked but readable, and every stamp leaning left', () => {
    for (let i = 0; i < 200; i++) {
      const l = lookOf(`guest-${i}`);
      expect(Math.abs(l.note)).toBeGreaterThanOrEqual(0.5);
      expect(Math.abs(l.note)).toBeLessThanOrEqual(1.8);
      expect(l.stamp).toBeLessThan(0);
      expect(l.stamp).toBeGreaterThanOrEqual(-2.8);
      expect([0, 1, 2, 3]).toContain(l.pin);
      expect(l.inkX).toBeGreaterThanOrEqual(0);
      expect(l.inkY).toBeLessThanOrEqual(70);
    }
  });
});

describe('unpin', () => {
  const root = document.documentElement;
  afterEach(() => {
    delete root.dataset.style;
    delete root.dataset.motion;
  });
  const note = () => {
    const p = document.createElement('p');
    document.body.append(p);
    return p;
  };

  it('pulls the pin, then lifts the note off in Papercraft', () => {
    root.dataset.style = 'papercraft';
    const p = note();
    const t = unpin(p);
    expect(t.duration).toBe(UNPIN_MS);
    expect(p.classList.contains('is-unpinning')).toBe(true);
    // Still in place while the pin comes out.
    expect(t.css!(1, 0)).toMatch(/opacity: 1.000;transform: translate\(0.00px, 0.00px\)/);
    expect(t.css!(0, 1)).toMatch(/^opacity: 0.000;/);
  });
  it('only fades with reduced motion', () => {
    root.dataset.style = 'papercraft';
    root.dataset.motion = 'reduce';
    const p = note();
    const t = unpin(p);
    expect(t.duration).toBe(FADE_MS);
    expect(t.css!(0.5, 0.5)).toBe('opacity: 0.500');
    expect(p.classList.contains('is-unpinning')).toBe(false);
  });
  it('just goes in Minimal', () => {
    root.dataset.style = 'minimal';
    expect(unpin(note()).duration).toBe(0);
  });
});
