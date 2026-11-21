import { afterEach, describe, expect, it, vi } from 'vitest';
import { Appearance } from './stores/appearance.svelte';

afterEach(() => vi.unstubAllGlobals());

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
});
