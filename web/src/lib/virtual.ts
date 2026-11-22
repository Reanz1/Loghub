/** Rows of a fixed-height virtual list that need to be in the DOM. */
export interface Window {
  start: number;
  end: number;
  padTop: number;
  padBottom: number;
}

export function windowFor(
  scrollTop: number,
  viewport: number,
  rowHeight: number,
  count: number,
  overscan = 8,
): Window {
  if (count <= 0 || rowHeight <= 0) return { start: 0, end: 0, padTop: 0, padBottom: 0 };
  const first = Math.floor(Math.max(0, scrollTop) / rowHeight);
  const visible = Math.ceil(Math.max(0, viewport) / rowHeight) + 1;
  const start = Math.max(0, Math.min(count - 1, first - overscan));
  const end = Math.min(count, first + visible + overscan);
  return { start, end, padTop: start * rowHeight, padBottom: (count - end) * rowHeight };
}

/** Merges two id-sorted line lists, dropping duplicates and keeping the newest `cap`. */
export function mergeRows<T extends { id: number }>(a: T[], b: T[], cap = 5000): T[] {
  const out: T[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    const x = a[i];
    const y = b[j];
    let next: T;
    if (y === undefined || (x !== undefined && x.id < y.id)) next = a[i++];
    else if (x === undefined || y.id < x.id) next = b[j++];
    else {
      next = x;
      i++;
      j++;
    }
    if (out.length === 0 || out[out.length - 1].id !== next.id) out.push(next);
  }
  return out.length > cap ? out.slice(-cap) : out;
}
