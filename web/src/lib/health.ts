/** Usage thresholds, the same ones the alerts use (spec 7.6 and 7.9). */
export const HIGH_PCT = 80;
export const CRITICAL_PCT = 90;

export type Health = 'none' | 'ok' | 'high' | 'critical';

/** Health band of a usage percentage; `none` when there is no figure. */
export function health(pct: number | null | undefined): Health {
  if (pct == null || !Number.isFinite(pct)) return 'none';
  if (pct >= CRITICAL_PCT) return 'critical';
  if (pct >= HIGH_PCT) return 'high';
  return 'ok';
}

/** Words shown next to the figure, so health is never colour alone. */
export function healthLabel(h: Health): string {
  return h === 'high' || h === 'critical' ? h : '';
}

/** Worst of several bands, for a box or tray edge. */
export function worst(...hs: Health[]): Health {
  const order: Health[] = ['none', 'ok', 'high', 'critical'];
  return hs.reduce<Health>((a, b) => (order.indexOf(b) > order.indexOf(a) ? b : a), 'none');
}

/** The word printed next to a gauge: `stale` wins over the health word. */
export function gaugeWord(h: Health, stale: boolean): string {
  if (h === 'none') return '';
  return stale ? 'stale' : healthLabel(h);
}

/** What a screen reader hears for a gauge showing `text`. */
export function gaugeValueText(text: string, h: Health, stale: boolean): string {
  if (h === 'none') return 'no figure';
  const word = gaugeWord(h, stale);
  return word ? `${text}, ${word}` : text;
}
