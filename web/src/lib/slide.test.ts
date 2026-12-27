import { describe, expect, it } from 'vitest';
import {
  DESK_STEP_VW,
  FADE_MS,
  IN_SCALE,
  NUDGE,
  OUT_SCALE,
  PAGE_ORDER,
  REST,
  deskOffset,
  direction,
  dolly,
  dollyEasing,
  pageIndex,
  retarget,
  timing,
  viewOf,
  type LivePage,
  type SlideMode,
} from './slide';

const modes: SlideMode[] = ['paper', 'simple', 'fade'];
const STEP = 1500;
const at = (x: number, extra: Partial<LivePage['state']> = {}) => ({ ...REST, x, ...extra });

describe('direction from the sidebar order', () => {
  it('lists the shell views in sidebar order', () => {
    expect(PAGE_ORDER).toEqual(['/', '/settings/sources', '/settings/appearance', '/settings/security', '/settings/notifications', '/connect']);
  });

  it('ends with the API page, below Security', () => {
    expect(PAGE_ORDER.at(-1)).toBe('/connect');
    expect(viewOf('/connect')).toBe('/connect');
    expect(direction('/settings/security', '/connect')).toBe(1);
    expect(direction('/connect', '/')).toBe(-1);
  });

  it('down the list is 1 (content travels left), up is -1, same view is 0', () => {
    expect(direction('/', '/settings/sources')).toBe(1);
    expect(direction('/settings/sources', '/settings/security')).toBe(1);
    expect(direction('/settings/security', '/settings/appearance')).toBe(-1);
    expect(direction('/settings/appearance', '/')).toBe(-1);
    expect(direction('/settings/sources', '/settings/sources')).toBe(0);
  });

  it('treats any other route as the dashboard', () => {
    expect(viewOf('/nowhere')).toBe('/');
    expect(viewOf('/login')).toBe('/');
    expect(pageIndex('/login')).toBe(0);
    expect(direction('/login', '/settings/security')).toBe(1);
  });
});

describe('timing per mode', () => {
  it('paper is a 450–600 ms camera move with parallax and the sliding tape', () => {
    const t = timing('paper');
    expect(t.duration).toBeGreaterThanOrEqual(450);
    expect(t.duration).toBeLessThanOrEqual(600);
    expect(t.easing.startsWith('linear(')).toBe(true);
    expect(t.deskStep).toBe(DESK_STEP_VW);
    expect(t.marker).toBe(true);
  });

  it('paper falls back to a cubic-bezier where linear() is missing', () => {
    expect(timing('paper', false).easing).toMatch(/^cubic-bezier\(/);
  });

  it('minimal is a 180–220 ms slide without parallax', () => {
    const t = timing('simple');
    expect(t.duration).toBeGreaterThanOrEqual(180);
    expect(t.duration).toBeLessThanOrEqual(220);
    expect(t.deskStep).toBe(0);
    expect(t.marker).toBe(false);
  });

  it('reduced motion is a 150 ms fade', () => {
    const t = timing('fade');
    expect(t.duration).toBe(FADE_MS);
    expect(FADE_MS).toBe(150);
    expect(t.deskStep).toBe(0);
    expect(t.marker).toBe(false);
  });
});

describe('the camera curve', () => {
  it('starts and ends at rest', () => {
    expect(dolly(0)).toBe(0);
    expect(dolly(1)).toBeCloseTo(1, 10);
    expect(dolly(-1)).toBe(0);
    expect(dolly(2)).toBeCloseTo(1, 10);
  });

  it('starts soft and settles soft', () => {
    const h = 1e-3;
    expect(dolly(h) / h).toBeLessThan(0.01);
    expect(Math.abs(dolly(1) - dolly(1 - h)) / h).toBeLessThan(0.01);
  });

  it('overshoots by a hair at most (under 1 %)', () => {
    let peak = 0;
    for (let i = 0; i <= 1000; i++) peak = Math.max(peak, dolly(i / 1000));
    expect(peak).toBeGreaterThan(1);
    expect(peak).toBeLessThan(1.01);
  });

  it('is written out as an even linear() easing', () => {
    const e = dollyEasing(20);
    const pts = e.slice('linear('.length, -1).split(', ').map(Number);
    expect(pts).toHaveLength(21);
    expect(pts[0]).toBe(0);
    expect(pts.at(-1)).toBe(1);
  });
});

describe('the desk', () => {
  it('moves by a tenth or so of a board per sidebar step, the same way as the boards', () => {
    // A board travels a viewport width (100vw); the desk about 10–15 % of that.
    expect(DESK_STEP_VW).toBeGreaterThanOrEqual(10);
    expect(DESK_STEP_VW).toBeLessThanOrEqual(15);
    expect(deskOffset('paper', '/')).toBe(0);
    expect(deskOffset('paper', '/settings/sources')).toBe(-DESK_STEP_VW);
    expect(deskOffset('paper', '/settings/security')).toBe(-3 * DESK_STEP_VW);
    expect(deskOffset('paper', '/connect')).toBe(-5 * DESK_STEP_VW);
  });

  it('stays home with reduced motion', () => {
    for (const p of PAGE_ORDER) expect(Math.abs(deskOffset('fade', p))).toBe(0);
  });
});

describe('retarget: paper', () => {
  it('lays the next board one step to the right going down, and pans to it', () => {
    const r = retarget('paper', 1, STEP, [{ id: 1, path: '/', state: REST }], '/settings/sources');
    expect(r.reuse).toBeNull();
    expect(r.enter.x).toBe(STEP);
    expect(r.enter.scale).toBe(IN_SCALE);
    expect(r.to.get(1)).toMatchObject({ x: -STEP, scale: OUT_SCALE, opacity: 1 });
    expect(r.to.get(1)!.shade).toBeGreaterThan(0);
  });

  it('lays it to the left going up', () => {
    const r = retarget('paper', -1, STEP, [{ id: 1, path: '/settings/security', state: REST }], '/');
    expect(r.enter.x).toBe(-STEP);
    expect(r.to.get(1)!.x).toBe(STEP);
  });

  it('mid-slide, carries on to a further page as one rigid strip: nothing overlaps, everything else ends off screen', () => {
    // Dashboard → Sources, 40 % of the way: a second click on Security.
    const live: LivePage[] = [
      { id: 1, path: '/', state: at(-0.4 * STEP, { scale: 0.99 }) },
      { id: 2, path: '/settings/sources', state: at(0.6 * STEP, { scale: 0.99 }) },
    ];
    const r = retarget('paper', 1, STEP, live, '/settings/security');
    expect(r.reuse).toBeNull();
    expect(r.enter.x).toBeCloseTo(1.6 * STEP);
    const shift = -r.enter.x;
    for (const p of live) {
      const to = r.to.get(p.id)!;
      expect(to.x).toBeCloseTo(p.state.x + shift);
      expect(Math.abs(to.x)).toBeGreaterThanOrEqual(STEP - 1e-6);
    }
    // Spacing between neighbours is kept.
    const xs = [...live.map((p) => r.to.get(p.id)!.x), 0].sort((a, b) => a - b);
    for (let i = 1; i < xs.length; i++) expect(xs[i] - xs[i - 1]).toBeCloseTo(STEP);
  });

  it('mid-slide, going back to the page that is leaving reuses it (no second copy)', () => {
    const live: LivePage[] = [
      { id: 1, path: '/', state: at(-0.3 * STEP) },
      { id: 2, path: '/settings/sources', state: at(0.7 * STEP) },
    ];
    const r = retarget('paper', -1, STEP, live, '/');
    expect(r.reuse).toBe(1);
    expect(r.to.get(1)).toEqual(REST);
    expect(r.to.get(2)!.x).toBeCloseTo(STEP);
  });

  it('every page but the target ends at least one step away', () => {
    const live: LivePage[] = [
      { id: 1, path: '/', state: at(-1.3 * STEP) },
      { id: 2, path: '/settings/sources', state: at(-0.3 * STEP) },
      { id: 3, path: '/settings/security', state: at(0.7 * STEP) },
    ];
    for (const target of PAGE_ORDER) {
      for (const dir of [-1, 1] as const) {
        const r = retarget('paper', dir, STEP, live, target);
        for (const p of live) {
          const to = r.to.get(p.id)!;
          if (p.id === r.reuse) expect(to).toEqual(REST);
          else expect(Math.abs(to.x)).toBeGreaterThanOrEqual(STEP - 1e-6);
        }
      }
    }
  });
});

describe('retarget: minimal and reduced motion', () => {
  it('minimal nudges by 16–24 px and crossfades, same direction rule', () => {
    expect(NUDGE).toBeGreaterThanOrEqual(16);
    expect(NUDGE).toBeLessThanOrEqual(24);
    const down = retarget('simple', 1, STEP, [{ id: 1, path: '/', state: REST }], '/settings/sources');
    expect(down.enter).toMatchObject({ x: NUDGE, opacity: 0, scale: 1, shade: 0 });
    expect(down.to.get(1)).toMatchObject({ x: -NUDGE, opacity: 0 });
    const up = retarget('simple', -1, STEP, [{ id: 1, path: '/settings/sources', state: REST }], '/');
    expect(up.enter.x).toBe(-NUDGE);
    expect(up.to.get(1)!.x).toBe(NUDGE);
  });

  it('reduced motion moves nothing, only fades', () => {
    const r = retarget('fade', 1, STEP, [{ id: 1, path: '/', state: REST }], '/settings/security');
    expect(r.enter).toEqual({ x: 0, scale: 1, shade: 0, opacity: 0 });
    expect(r.to.get(1)).toEqual({ x: 0, scale: 1, shade: 0, opacity: 0 });
  });

  it('an interrupted crossfade fades every old page out and reuses a page still on screen', () => {
    for (const m of modes.filter((x) => x !== 'paper')) {
      const live: LivePage[] = [
        { id: 1, path: '/', state: at(0, { opacity: 0.4 }) },
        { id: 2, path: '/settings/sources', state: at(0, { opacity: 0.6 }) },
      ];
      const r = retarget(m, -1, STEP, live, '/');
      expect(r.reuse).toBe(1);
      expect(r.to.get(1)).toEqual(REST);
      expect(r.to.get(2)!.opacity).toBe(0);
    }
  });
});
