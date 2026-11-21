import { describe, expect, it, vi } from 'vitest';
import { SPECS, TEXTURES, createTextureCache, rng } from './textures';

describe('rng', () => {
  it('is deterministic per seed', () => {
    const a = rng(42);
    const b = rng(42);
    const xs = [a(), a(), a()];
    expect([b(), b(), b()]).toEqual(xs);
    expect(xs.every((x) => x >= 0 && x < 1)).toBe(true);
    expect(rng(43)()).not.toBe(xs[0]);
  });
});

describe('texture cache', () => {
  it('renders each texture once and shares the URL', async () => {
    const render = vi.fn(async () => new Blob(['x']));
    let n = 0;
    const cache = createTextureCache(render, () => `blob:t${n++}`);
    const [a, b] = await Promise.all([cache.get('paper'), cache.get('paper')]);
    expect(a).toBe('blob:t0');
    expect(b).toBe(a);
    expect(render).toHaveBeenCalledTimes(1);
  });

  it('sets a custom property per texture and skips ones that fail', async () => {
    const cache = createTextureCache(
      async (name) => (name === 'felt' ? null : new Blob([name])),
      (b) => `blob:${b.size}`,
    );
    const root = document.createElement('div');
    expect(await cache.apply(root, ['paper', 'felt'])).toBe(1);
    expect(root.style.getPropertyValue('--tex-paper')).toBe('url("blob:5")');
    expect(root.style.getPropertyValue('--tex-felt')).toBe('');
  });

  it('blurs only the table, the background layer', () => {
    expect(TEXTURES.filter((t) => SPECS[t].blur)).toEqual(['table']);
  });
});
