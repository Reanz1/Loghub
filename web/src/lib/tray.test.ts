import { describe, expect, it } from 'vitest';
import {
  DROP_Y,
  FADE_MS,
  FLAP_OPEN,
  ITEM_MS,
  MIN_STEP,
  PAPER_MAX,
  SIMPLE_MAX,
  castShadow,
  DARK_MAX,
  darkFrames,
  darkness,
  drop,
  dropFrames,
  flapFrames,
  flapLight,
  flapOpacity,
  itemDelay,
  land,
  plan,
  rest,
  swing,
  tapeFrames,
  totalMs,
  valueAt,
  type Step,
  type TrayDir,
  type TrayMode,
  type TrayState,
} from './tray';

const modes: TrayMode[] = ['paper', 'simple', 'fade'];
const dirs: TrayDir[] = ['close', 'open'];
const find = (steps: Step[], part: Step['part']) => {
  const s = steps.find((x) => x.part === part);
  if (!s) throw new Error(`no ${part}`);
  return s;
};
const end = (s: Step) => s.delay + s.duration;

describe('rest states', () => {
  it('open: full height, flaps standing clear, no tape; shut: lid height, flaps flat, taped', () => {
    for (const m of modes) {
      expect(rest(m, 'open')).toMatchObject({ height: 1, back: FLAP_OPEN, front: FLAP_OPEN, tape: 0, content: 1 });
      expect(rest(m, 'close')).toMatchObject({ height: 0, back: 0, front: 0, tape: 1, lid: 1 });
    }
  });

  it('paper keeps the contents opaque under the lid; minimal and reduced motion fade them', () => {
    expect(rest('paper', 'close').content).toBe(1);
    expect(rest('simple', 'close').content).toBe(0);
    expect(rest('fade', 'close').content).toBe(0);
    expect(rest('fade', 'open').lid).toBe(0);
  });
});

describe('full moves', () => {
  it('paper takes 500–700 ms each way, minimal 200–240 ms, reduced motion 150 ms', () => {
    for (const d of dirs) {
      expect(totalMs(plan('paper', d, null, 5))).toBeGreaterThanOrEqual(500);
      expect(totalMs(plan('paper', d, null, 5))).toBeLessThanOrEqual(PAPER_MAX);
      expect(totalMs(plan('simple', d))).toBeGreaterThanOrEqual(200);
      expect(totalMs(plan('simple', d))).toBeLessThanOrEqual(SIMPLE_MAX);
      expect(totalMs(plan('fade', d))).toBe(FADE_MS);
    }
  });

  it('every step runs from one rest state to the other', () => {
    for (const m of modes) {
      for (const d of dirs) {
        const a = rest(m, d === 'open' ? 'close' : 'open');
        const b = rest(m, d);
        for (const s of plan(m, d)) {
          const k = s.part as keyof TrayState;
          expect([s.from, s.to], `${m} ${d} ${s.part}`).toEqual([a[k], b[k]]);
        }
      }
    }
  });

  it('reduced motion only fades; minimal only collapses; neither has flaps or tape', () => {
    expect(plan('fade', 'close').map((s) => s.part).sort()).toEqual(['content', 'lid']);
    expect(plan('simple', 'open', null, 5).map((s) => s.part).sort()).toEqual(['content', 'height']);
  });

  it('paper shut: back flap, then the front one over it, then the box flattens, then the tape', () => {
    const p = plan('paper', 'close');
    const [back, front, height, tape] = ['back', 'front', 'height', 'tape'].map((x) => find(p, x as Step['part']));
    expect(back.delay).toBe(0);
    expect(front.delay).toBeGreaterThan(back.delay);
    expect(end(front)).toBeGreaterThan(end(back));
    expect(height.delay).toBeGreaterThanOrEqual(end(back));
    expect(tape.delay).toBeGreaterThan(height.delay);
    expect(end(tape)).toBe(totalMs(p));
  });

  it('paper open: tape off quickly, the box rises, front then back flap swing out, boxes drop in one by one', () => {
    const p = plan('paper', 'open', null, 4);
    const [tape, height, front, back] = ['tape', 'height', 'front', 'back'].map((x) => find(p, x as Step['part']));
    expect(tape.delay).toBe(0);
    expect(tape.duration).toBeLessThanOrEqual(120);
    expect(height.delay).toBeLessThan(front.delay);
    expect(front.delay).toBeLessThan(back.delay);
    const items = p.filter((s) => s.part.startsWith('item:'));
    expect(items.map((s) => s.part)).toEqual(['item:0', 'item:1', 'item:2', 'item:3']);
    expect(items[0].delay).toBeGreaterThan(front.delay);
    for (let i = 1; i < items.length; i++) expect(items[i].delay).toBeGreaterThan(items[i - 1].delay);
  });

  it('only paper open drops boxes in, and never past PAPER_MAX however many there are', () => {
    expect(plan('paper', 'close', null, 5).some((s) => s.part.startsWith('item:'))).toBe(false);
    expect(plan('simple', 'open', null, 5).some((s) => s.part.startsWith('item:'))).toBe(false);
    for (const n of [1, 2, 6, 30]) {
      expect(totalMs(plan('paper', 'open', null, n))).toBeLessThanOrEqual(PAPER_MAX);
      expect(itemDelay(n - 1, n) + ITEM_MS).toBeLessThanOrEqual(PAPER_MAX);
    }
  });
});

describe('turning back mid-move', () => {
  const half: TrayState = { height: 0.6, back: 20, front: 70, dark: 0.7, tape: 0, content: 1, lid: 1 };

  it('starts every part where it is and ends it at the other rest state, sooner than a full move', () => {
    for (const d of dirs) {
      const p = plan('paper', d, half, 5);
      const target = rest('paper', d);
      for (const s of p) {
        const k = s.part as keyof TrayState;
        expect(s.from, `${d} ${s.part}`).toBe(half[k]);
        expect(s.to, `${d} ${s.part}`).toBe(target[k]);
        expect(s.duration).toBeGreaterThanOrEqual(MIN_STEP);
      }
      expect(totalMs(p)).toBeLessThan(totalMs(plan('paper', d)));
    }
  });

  it('keeps every part, even one already at its target, so nothing falls back to the rest styles mid-move', () => {
    const p = plan('paper', 'open', half);
    expect(p.map((s) => s.part).sort()).toEqual(['back', 'dark', 'front', 'height', 'tape']);
    expect(find(p, 'tape')).toMatchObject({ from: 0, to: 0 });
  });

  it('drops no boxes in: they are in place under the flaps', () => {
    expect(plan('paper', 'open', half, 5).some((s) => s.part.startsWith('item:'))).toBe(false);
  });

  it('works the same way in minimal and reduced motion', () => {
    const p = plan('simple', 'close', { ...half, content: 0.5 });
    expect(find(p, 'content')).toMatchObject({ from: 0.5, to: 0 });
    expect(find(p, 'height')).toMatchObject({ from: 0.6, to: 0 });
    expect(totalMs(plan('fade', 'open', { ...half, content: 0.4, lid: 0.6 }))).toBeLessThanOrEqual(FADE_MS);
  });
});

describe('curves', () => {
  it('a flap falls shut faster and faster, knocks, bounces up a hair and lies still', () => {
    expect(land(0)).toBe(0);
    expect(land(1)).toBe(1);
    const xs = Array.from({ length: 101 }, (_, i) => land(i / 100));
    expect(Math.min(...xs.slice(85, 100))).toBeLessThan(0.99);
    expect(Math.max(...xs)).toBeLessThanOrEqual(1);
    expect(land(0.2) - land(0.1)).toBeLessThan(land(0.7) - land(0.6));
  });

  it('a flap swings open smoothly; a box drops past its place and settles', () => {
    expect([swing(0), swing(1)]).toEqual([0, 1]);
    expect(drop(0)).toBe(0);
    expect(drop(1)).toBeCloseTo(1, 6);
    expect(Math.max(...Array.from({ length: 101 }, (_, i) => drop(i / 100)))).toBeGreaterThan(1);
  });

  it('values follow the curve between from and to', () => {
    const s: Step = { part: 'back', delay: 0, duration: 100, easing: 'linear', curve: 'land', from: 96, to: 0 };
    expect(valueAt(s, 0)).toBe(96);
    expect(valueAt(s, 1)).toBe(0);
    expect(valueAt({ ...s, curve: 'ease' }, 0.5)).toBe(48);
  });
});

describe('the cardboard', () => {
  it('the back flap darkens as it stands (it faces away from the key light); the front one catches it', () => {
    expect(flapLight('back', 0)).toEqual({ shade: 0, shine: 0 });
    expect(flapLight('back', 60).shade).toBeGreaterThan(flapLight('back', 20).shade);
    expect(flapLight('front', 30).shine).toBeGreaterThan(0);
    expect(flapLight('front', 30).shade).toBe(0);
  });

  it('a flap is there over the box and gone past upright', () => {
    expect(flapOpacity(0)).toBe(1);
    expect(flapOpacity(85)).toBe(1);
    expect(flapOpacity(FLAP_OPEN)).toBe(0);
  });

  it('the back flap throws no shadow lying flat or standing up, a soft edge in between', () => {
    expect(castShadow(0).opacity).toBe(0);
    expect(castShadow(FLAP_OPEN).opacity).toBe(0);
    expect(castShadow(45).opacity).toBeGreaterThan(0.3);
    // a soft edge just past the flap, never a sheet far ahead of it
    for (const a of [10, 30, 45, 60, 80]) {
      const edge = Math.cos((a * Math.PI) / 180);
      expect(castShadow(a).reach - edge).toBeLessThanOrEqual(0.22);
    }
    // nothing while the flap still stands over the rim
    expect(castShadow(90).opacity).toBe(0);
    expect(castShadow(84).opacity).toBeLessThan(0.15);
  });

  it('flap keyframes turn the back flap one way and the front the other; only the back casts', () => {
    const s: Step = { part: 'back', delay: 0, duration: 290, easing: 'linear', curve: 'land', from: FLAP_OPEN, to: 0 };
    const b = flapFrames('back', s);
    const f = flapFrames('front', { ...s, part: 'front' });
    expect(b.flap).toHaveLength(17);
    expect(b.flap[0].transform).toBe(`rotateX(${FLAP_OPEN}.00deg)`);
    expect(f.flap[0].transform).toBe(`rotateX(-${FLAP_OPEN}.00deg)`);
    expect(b.flap.at(-1)).toMatchObject({ transform: 'rotateX(0.00deg)', opacity: 1, offset: 1 });
    expect(b.cast).toHaveLength(17);
    expect(f.cast).toHaveLength(0);
  });

  it('a box drops from above, faded, into its place', () => {
    const s: Step = { part: 'item:0', delay: 0, duration: ITEM_MS, easing: 'linear', curve: 'drop', from: 0, to: 1 };
    const k = dropFrames(s);
    expect(k[0]).toMatchObject({ translate: `0px ${(-DROP_Y).toFixed(2)}px`, opacity: 0 });
    expect(k.at(-1)).toMatchObject({ translate: '0px 0.00px', opacity: 1 });
  });

  it('the tape is laid from the left and peeled off, lifting', () => {
    const lay = tapeFrames({ part: 'tape', delay: 0, duration: 100, easing: 'linear', curve: 'ease', from: 0, to: 1 });
    expect(lay[0]).toMatchObject({ transform: 'scaleX(0.000)', transformOrigin: 'left center' });
    expect(lay[1]).toMatchObject({ transform: 'scaleX(1.000)' });
    const peel = tapeFrames({ part: 'tape', delay: 0, duration: 100, easing: 'linear', curve: 'ease', from: 1, to: 0 });
    expect(peel[0].transform).toContain('scaleX(1.000)');
    expect(peel[1].transform).toContain('scaleX(0.000)');
    expect(peel[1].transform).toContain('-3.00px');
  });
});

describe('the inside darkens with the flaps, not ahead of them', () => {
  it('is light with the flaps open and darkest shut', () => {
    expect(darkness(FLAP_OPEN, FLAP_OPEN)).toBe(0);
    expect(darkness(0, 0)).toBe(1);
    expect(darkness(45, 45)).toBeGreaterThan(darkness(60, 60));
    // half closed still lets most of the light in
    expect(darkness(60, 60)).toBeLessThan(0.15);
  });

  it('closing: barely dark while the flaps still stand, fully dark once they lie', () => {
    const steps = plan('paper', 'close');
    const flaps = steps.filter((x) => x.part === 'back' || x.part === 'front');
    const start = Math.min(...flaps.map((f) => f.delay));
    const end = Math.max(...flaps.map((f) => f.delay + f.duration));
    const frames = darkFrames(flaps, start, end);
    const at = (t: number) => {
      const p = (t - start) / (end - start);
      return Number(frames.reduce((a, b) => (Math.abs(Number(b.offset) - p) < Math.abs(Number(a.offset) - p) ? b : a)).opacity);
    };
    expect(at(start)).toBe(0);
    expect(at(100)).toBeLessThan(0.02 * DARK_MAX * 10); // under a fifth of the way at 100 ms
    expect(at(end)).toBeCloseTo(DARK_MAX, 3);
    const ops = frames.map((f) => Number(f.opacity));
    // never lighter on the way shut than a moment before, beyond the flaps' small bounce
    ops.slice(1).forEach((o, i) => expect(o).toBeGreaterThanOrEqual(ops[i] - 0.06));
  });

  it('opening: stays dark until the flaps lift off', () => {
    const steps = plan('paper', 'open');
    const flaps = steps.filter((x) => x.part === 'back' || x.part === 'front');
    const start = Math.min(...flaps.map((f) => f.delay));
    const end = Math.max(...flaps.map((f) => f.delay + f.duration));
    const frames = darkFrames(flaps, start, end);
    expect(Number(frames[0].opacity)).toBeCloseTo(DARK_MAX, 3);
    expect(Number(frames.at(-1)!.opacity)).toBe(0);
  });
});
