import { describe, expect, it } from 'vitest';
import { mergeRows, windowFor } from './virtual';

describe('windowFor', () => {
  it('renders only the visible rows plus overscan', () => {
    const w = windowFor(2000, 400, 20, 10_000, 5);
    expect(w.start).toBe(95);
    expect(w.end).toBe(100 + 21 + 5);
    expect(w.padTop).toBe(95 * 20);
    expect(w.padTop + (w.end - w.start) * 20 + w.padBottom).toBe(10_000 * 20);
  });
  it('clamps at both ends', () => {
    expect(windowFor(-50, 400, 20, 3)).toEqual({ start: 0, end: 3, padTop: 0, padBottom: 0 });
    expect(windowFor(0, 400, 20, 0)).toEqual({ start: 0, end: 0, padTop: 0, padBottom: 0 });
    const w = windowFor(1e9, 400, 20, 100);
    expect(w.end).toBe(100);
    expect(w.padBottom).toBe(0);
  });
});

describe('mergeRows', () => {
  const r = (id: number) => ({ id });
  it('merges by id without duplicates', () => {
    expect(mergeRows([r(1), r(3), r(5)], [r(2), r(3), r(6)]).map((x) => x.id)).toEqual([1, 2, 3, 5, 6]);
  });
  it('keeps the newest rows under the cap', () => {
    expect(mergeRows([r(1), r(2)], [r(3), r(4)], 3).map((x) => x.id)).toEqual([2, 3, 4]);
  });
});
