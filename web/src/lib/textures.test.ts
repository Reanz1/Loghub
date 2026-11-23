import { describe, expect, it, vi } from 'vitest';
import {
  SPECS,
  TEXTURES,
  canvasReadable,
  createTextureCache,
  crinkleSvg,
  crinkleUrl,
  packet,
  packetVars,
  resetCanvasCheck,
  rng,
} from './textures';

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

describe('packet', () => {
  it('folds each box the same way every time, and the layers show 3-8 px out of line', () => {
    expect(packet(4)).toEqual(packet(4));
    expect(packet(4)).not.toEqual(packet(5));
    for (let id = 1; id < 50; id++) {
      const { ply, crease } = packet(id);
      expect(ply[1]).toBeGreaterThanOrEqual(3);
      expect(ply[4]).toBeGreaterThan(ply[1]);
      expect(ply[4]).toBeLessThanOrEqual(8.5);
      expect(crease.at).toBeGreaterThan(50);
      expect(crease.at).toBeLessThan(72);
    }
    expect(packetVars(4)).toMatch(/--ply1-y:[\d.]+px;.*--crease-at:[\d.]+%$/);
  });
});

describe('canvasReadable', () => {
  const fakeDoc = (read: (n: number) => Uint8ClampedArray | null) =>
    ({
      createElement: () => ({
        getContext: () => {
          const fills: string[] = [];
          return {
            set fillStyle(v: string) {
              fills.push(v);
            },
            fillRect: () => {},
            getImageData: () => ({ data: read(fills.length) }),
          };
        },
      }),
    }) as unknown as Document;
  const honest = () => {
    const d = new Uint8ClampedArray(32);
    for (let px = 0; px < 8; px++) d.set(px % 4 < 2 ? [0x0b, 0xc8, 0x1e, 255] : [0xf0, 0x14, 0x5a, 255], px * 4);
    return d;
  };

  it('trusts a canvas that reads back what was drawn', () => {
    resetCanvasCheck();
    expect(canvasReadable(fakeDoc(honest))).toBe(true);
  });

  it('refuses a canvas that hands back noise or white (resist fingerprinting)', () => {
    resetCanvasCheck();
    expect(canvasReadable(fakeDoc(() => new Uint8ClampedArray(32).fill(255)))).toBe(false);
    resetCanvasCheck();
    expect(
      canvasReadable(
        fakeDoc(() => {
          const d = honest();
          d[5] ^= 1; // one bit of noise is enough
          return d;
        }),
      ),
    ).toBe(false);
  });

  it('refuses where there is no canvas', () => {
    resetCanvasCheck();
    expect(canvasReadable({ createElement: () => ({ getContext: () => null }) } as unknown as Document)).toBe(false);
    resetCanvasCheck();
  });
});
