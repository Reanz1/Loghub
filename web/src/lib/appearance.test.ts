import { afterEach, describe, expect, it, vi } from 'vitest';
import { Appearance } from './stores/appearance.svelte';

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe('Appearance', () => {
  it('follows prefers-reduced-motion changes', () => {
    let cb: () => void = () => {};
    const mq = {
      matches: false,
      addEventListener: (_: string, f: () => void) => (cb = f),
    };
    vi.stubGlobal('matchMedia', () => mq);
    const a = new Appearance();
    a.apply();
    expect(document.documentElement.dataset.motion).toBe('full');
    mq.matches = true;
    cb();
    expect(document.documentElement.dataset.motion).toBe('reduce');
  });

  it('remembers the last style and motion in this browser', () => {
    const a = new Appearance();
    a.style = 'minimal';
    a.reduceMotion = true;
    a.apply();
    const b = new Appearance();
    expect(b.style).toBe('minimal');
    expect(b.reduceMotion).toBe(true);
    b.apply();
    expect(document.documentElement.dataset.style).toBe('minimal');
    expect(document.documentElement.dataset.motion).toBe('reduce');
  });

  it('ignores a damaged stored value', () => {
    localStorage.setItem('loghub.appearance', '{not json');
    expect(new Appearance().style).toBe('papercraft');
  });
});
