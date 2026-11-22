import { describe, expect, it, vi } from 'vitest';
import { SPECS, TEXTURES, createTextureCache, crinkleSvg, crinkleUrl, rng } from './textures';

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

describe('crinkle', () => {
  it('is the same for the same box and different for another', () => {
    expect(crinkleSvg(7)).toBe(crinkleSvg(7));
    expect(crinkleSvg(8)).not.toBe(crinkleSvg(7));
  });

  it('draws each crease as a dark valley line beside a light one, faded at the ends', () => {
    const svg = crinkleSvg(3, { count: 4 });
    const doc = new DOMParser().parseFromString(svg, 'image/svg+xml');
    expect(doc.querySelector('parsererror')).toBeNull();
    const creases = doc.querySelectorAll('g[mask]');
    expect(creases.length).toBeGreaterThanOrEqual(4);
    for (const g of creases) {
      const strokes = [...g.querySelectorAll('path')].map((p) => p.getAttribute('stroke'));
      expect(strokes).toContain('#fff');
      expect(strokes).toContain('#3c2814');
    }
    const stops = [...doc.querySelectorAll('linearGradient')[0].querySelectorAll('stop')];
    expect(stops[0].getAttribute('stop-opacity')).toBe('0');
    expect(stops.at(-1)!.getAttribute('stop-opacity')).toBe('0');
  });

  it('stays faint, so text on the paper keeps its contrast', () => {
    const svg = crinkleSvg(11, { count: 12 });
    const dark = [...svg.matchAll(/stroke="#3c2814" stroke-opacity="([\d.]+)"/g)].map((m) => Number(m[1]));
    expect(Math.max(...dark)).toBeLessThanOrEqual(0.13);
  });

  it('is a CSS url with no network reference', () => {
    const u = crinkleUrl(5);
    expect(u.startsWith('url("data:image/svg+xml,')).toBe(true);
    expect(u).not.toMatch(/https?%3A%2F%2F(?!www\.w3\.org)/);
  });
});
