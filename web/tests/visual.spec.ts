// Screenshots and checks of the dashboard in both styles, against the dev
// stack started by `scripts/dev-stack.sh up` (credentials from its state file).
import { execFileSync } from 'node:child_process';
import { readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Locator, type Page } from '@playwright/test';

const SHOTS = join(import.meta.dirname, '__screenshots__');
mkdirSync(SHOTS, { recursive: true });

// The dev stack knows where its state lives.
const statePath = execFileSync(join(import.meta.dirname, '../../scripts/dev-stack.sh'), ['state-path'], {
  encoding: 'utf8',
}).trim();
const creds = JSON.parse(readFileSync(statePath, 'utf8')) as {
  username: string;
  password: string;
};

test.describe.configure({ mode: 'serial' });

let errors: string[] = [];
test.beforeEach(({ page }) => {
  errors = [];
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text());
  });
  page.on('pageerror', (e) => errors.push(String(e)));
});
test.afterEach(() => {
  expect(errors, 'console errors').toEqual([]);
});

async function login(page: Page) {
  await page.goto('/');
  await page.getByLabel('Username').fill(creds.username);
  await page.getByLabel('Password').fill(creds.password);
  await page.getByRole('button', { name: 'Sign in' }).click();
  // Trays may start shut (Appearance setting), so wait for a tray, not a box.
  await expect(page.locator('.tray').first()).toBeVisible();
}

async function setStyle(page: Page, style: 'papercraft' | 'minimal') {
  await page.evaluate(async (style) => {
    const s = await (await fetch('/api/v1/auth/state')).json();
    const r = await fetch('/api/v1/settings/appearance', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': s.csrf },
      body: JSON.stringify({ style, reduce_motion: false, hide_stopped: false, trays_closed: false }),
    });
    if (!r.ok) throw new Error(`appearance ${r.status}`);
  }, style);
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-style', style);
  await expect(page.locator('[data-box]').first()).toBeVisible();
}

/** The box of the chattiest demo container, once it shows log lines. */
async function demoBox(page: Page, name = 'loghub-demo-media') {
  const box = page.locator('[data-box]', { hasText: name });
  await expect(box.locator('[data-line]').first()).toBeVisible({ timeout: 20_000 });
  return box;
}

async function contrast(page: Page, include?: string) {
  let b = new AxeBuilder({ page }).withRules(['color-contrast']);
  if (include) b = b.include(include);
  const r = await b.analyze();
  const where = r.violations.flatMap((v) => v.nodes.map((n) => `${n.target.join(' ')}: ${n.failureSummary}`));
  expect(where, 'color-contrast violations').toEqual([]);
}

/**
 * axe cannot judge text over background images (it reports them as
 * "incomplete"), and Papercraft puts faint paper textures under text. This
 * check measures every text run under `scope` against the solid colours
 * stacked beneath it, darkened by 8 % for the worst texture fibre, with the
 * highlighter's pink added under error lines, and requires WCAG AA.
 */
async function texturedContrast(page: Page, scope: string) {
  const failures = await page.evaluate((scope) => {
    type C = [number, number, number, number];
    const parse = (s: string): C => {
      const srgb = s.match(/color\(srgb ([^)]+)\)/);
      const m = srgb ?? s.match(/rgba?\(([^)]+)\)/);
      if (!m) return [0, 0, 0, 0];
      const p = m[1].split(/[ ,/]+/).filter(Boolean).map(Number);
      const k = srgb ? 255 : 1;
      return [p[0] * k, p[1] * k, p[2] * k, p.length > 3 ? p[3] : 1];
    };
    const over = (top: C, under: C): C => {
      const a = top[3] + under[3] * (1 - top[3]);
      if (a === 0) return [0, 0, 0, 0];
      const ch = (i: number) => (top[i] * top[3] + under[i] * under[3] * (1 - top[3])) / a;
      return [ch(0), ch(1), ch(2), a];
    };
    const lum = (c: C) => {
      const f = (v: number) => {
        const s = v / 255;
        return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]);
    };
    const out: string[] = [];
    const root = document.querySelector(scope);
    if (!root) return [`no ${scope}`];
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    const seen = new Set<Element>();
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      const el = n.parentElement;
      if (!el || seen.has(el) || !n.textContent?.trim()) continue;
      seen.add(el);
      const r = el.getBoundingClientRect();
      if (r.width <= 1 || r.height <= 1 || el.closest('[aria-hidden="true"], .sr-only')) continue;
      const x = r.left + Math.min(r.width / 2, 20);
      const y = r.top + r.height / 2;
      // Text scrolled out of view cannot be probed (a clamped point lands on
      // whatever is at the edge of the viewport instead).
      if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) continue;
      const stack = document.elementsFromPoint(x, y);
      // Skip text that is scrolled out of view or covered by something else.
      if (!stack[0] || !(stack[0] === el || el.contains(stack[0]) || stack[0].contains(el))) continue;
      let bg: C = [0, 0, 0, 0];
      for (const e of stack) {
        const cs = getComputedStyle(e);
        if (cs.visibility === 'hidden' || Number(cs.opacity) === 0) continue;
        bg = over(bg, parse(cs.backgroundColor));
        if (bg[3] >= 0.999) break;
      }
      bg = over(bg, [255, 255, 255, 1]);
      if (el.closest('.lvl-error .txt')) bg = over([255, 96, 178, 0.5], bg);
      bg = [bg[0] * 0.92, bg[1] * 0.92, bg[2] * 0.92, 1];
      const fg = over(parse(getComputedStyle(el).color), bg);
      const [hi, lo] = [lum(fg), lum(bg)].sort((a, b) => b - a);
      const ratio = (hi + 0.05) / (lo + 0.05);
      const size = parseFloat(getComputedStyle(el).fontSize);
      const bold = Number(getComputedStyle(el).fontWeight) >= 700;
      const need = size >= 24 || (bold && size >= 18.66) ? 3 : 4.5;
      if (ratio < need) out.push(`${ratio.toFixed(2)} < ${need}: "${n.textContent.trim().slice(0, 40)}" (${el.className})`);
    }
    return out;
  }, scope);
  expect(failures, `contrast over textures in ${scope}`).toEqual([]);
}

/** Lets fonts and generated textures settle before a screenshot. */
async function foldBack(page: Page, dialog: Locator, box: Locator) {
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(box).toBeFocused();
}

async function settle(page: Page) {
  await page.evaluate(() => document.fonts.ready);
  const html = page.locator('html');
  if ((await html.getAttribute('data-style')) === 'papercraft') {
    await expect(html).toHaveAttribute('data-textures', 'ready');
  }
  await page.waitForTimeout(400);
}

test('papercraft: folded, unfolding, unfolded, keyboard and focus', async ({ page }) => {
  await login(page);
  await setStyle(page, 'papercraft');
  const box = await demoBox(page);
  await page.mouse.move(900, 300);
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'papercraft-folded.png') });
  await contrast(page);
  await texturedContrast(page, '.felt');

  // Frames of the unfold: freeze every animation and scrub through the move.
  await box.click();
  for (const t of [120, 250, 400, 480, 600, 700, 800, 900, 1000]) {
    await page.evaluate((t) => {
      for (const a of document.getAnimations()) {
        a.pause();
        a.currentTime = t;
      }
    }, t);
    const name = t === 480 ? 'papercraft-unfolding.png' : `papercraft-unfold-${t}.png`;
    await page.screenshot({ path: join(SHOTS, name) });
  }
  await page.evaluate(() => document.getAnimations().forEach((a) => a.play()));

  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveAttribute('aria-modal', 'true');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'papercraft-unfolded.png') });
  await contrast(page, 'dialog');
  await texturedContrast(page, 'dialog');

  // Focus stays in the sheet.
  for (let i = 0; i < 8; i++) {
    await page.keyboard.press('Tab');
    expect(await page.evaluate(() => !!document.activeElement?.closest('dialog'))).toBe(true);
  }

  // Esc folds it back and focus returns to the box.
  await foldBack(page, dialog, box);

  // Enter and Space open it from the keyboard.
  await page.keyboard.press('Enter');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await foldBack(page, dialog, box);
  await page.keyboard.press(' ');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await page.getByRole('button', { name: 'Close' }).click();
  await expect(dialog).toBeHidden();
  await expect(box).toBeFocused();

  // Frame times during a real unfold (reported, not asserted).
  await page.evaluate(() => {
    const w = window as unknown as { __frames: number[] };
    w.__frames = [];
    let last = performance.now();
    const end = last + 1200;
    const tick = (t: number) => {
      w.__frames.push(t - last);
      last = t;
      if (t < end) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  await box.click();
  await page.waitForTimeout(1300);
  const frames = await page.evaluate(() => (window as unknown as { __frames: number[] }).__frames.slice(1));
  const mean = frames.reduce((a, b) => a + b, 0) / frames.length;
  const worst = Math.max(...frames);
  writeFileSync(
    join(SHOTS, 'frame-times.json'),
    JSON.stringify({ frames: frames.length, mean_ms: +mean.toFixed(2), worst_ms: +worst.toFixed(2) }, null, 2),
  );
  console.log(`unfold frame time: mean ${mean.toFixed(2)} ms, worst ${worst.toFixed(2)} ms over ${frames.length} frames`);
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
});

test('minimal style', async ({ page }) => {
  await login(page);
  await setStyle(page, 'minimal');
  const box = await demoBox(page);
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'minimal.png') });
  await contrast(page);
  await box.click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'minimal-unfolded.png') });
  await contrast(page, 'dialog');
  await foldBack(page, dialog, box);
  await setStyle(page, 'papercraft');
});

test('reduced motion: fade, no drift', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await login(page);
  await expect(page.locator('html')).toHaveAttribute('data-motion', 'reduce');
  const box = await demoBox(page);
  await page.mouse.move(100, 100);
  await page.mouse.move(1300, 800);
  await settle(page);
  // No camera drift: the background layer does not move with the pointer.
  const t = await page.evaluate(() => {
    const el = document.querySelector('[data-camera]');
    return el ? getComputedStyle(el).transform : 'none';
  });
  expect(['none', 'matrix(1, 0, 0, 1, 0, 0)']).toContain(t);
  await box.click();
  // Every animation the unfold started is a fade of at most 150 ms.
  const longest = await page.evaluate(() =>
    Math.max(0, ...document.getAnimations().map((a) => Number(a.effect?.getComputedTiming().endTime ?? 0))),
  );
  expect(longest).toBeLessThanOrEqual(150);
  const dialog = page.getByRole('dialog');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'reduced-motion.png') });
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
});

test('phone 390px', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await login(page);
  await demoBox(page);
  await settle(page);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await contrast(page);
  await page.screenshot({ path: join(SHOTS, 'phone-390px-screen.png') });
  // The whole page in one picture. A fullPage capture draws fixed layers
  // (vignette, grain) only over the first screen, which leaves a false seam,
  // so make the viewport as tall as the page instead.
  const height = await page.evaluate(() => document.documentElement.scrollHeight);
  await page.setViewportSize({ width: 390, height });
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'phone-390px.png') });
});

test('page slide: camera dolly between pages, back, interrupt, focus', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  await setStyle(page, 'papercraft');
  await demoBox(page);
  await page.mouse.move(120, 860);
  await settle(page);
  const side = page.getByRole('navigation', { name: 'Main' });
  const link = (name: string) => side.getByRole('link', { name, exact: true });
  const pages = page.locator('main .felt');

  /** Pauses every animation at `t` ms and waits until that frame is on screen. */
  const freeze = (t: number) =>
    page.evaluate(
      (t) =>
        new Promise<void>((r) => {
          for (const a of document.getAnimations()) {
            a.pause();
            a.currentTime = t;
          }
          requestAnimationFrame(() => requestAnimationFrame(() => r()));
        }),
      t,
    );
  /** Freezes every animation at each time in turn and takes a picture. */
  async function scrub(name: string, times: number[]) {
    for (const t of times) {
      await freeze(t);
      await page.screenshot({ path: join(SHOTS, `slide-${name}-${t}.png`) });
    }
  }
  const play = () => page.evaluate(() => document.getAnimations().forEach((a) => a.play()));
  /** Mid-slide: the old page is still there, but inert and hidden from assistive tech. */
  async function bothThere(from: string, to: string) {
    await expect(pages).toHaveCount(2);
    const old = page.locator(`main .felt[data-page="${from}"]`);
    await expect(old).toHaveAttribute('aria-hidden', 'true');
    await expect(old).toHaveAttribute('inert', '');
    await expect(page.locator(`main .felt[data-page="${to}"]`)).not.toHaveAttribute('aria-hidden', 'true');
  }
  async function landed(path: string, heading: string) {
    await expect(pages).toHaveCount(1);
    await expect(pages).toHaveAttribute('data-page', path);
    await expect(pages).toBeInViewport({ ratio: 0.5 });
    expect(await pages.evaluate((el) => getComputedStyle(el).transform)).toBe('none');
    await expect(page.getByRole('heading', { level: 1, name: heading })).toBeFocused();
    expect(new URL(page.url()).pathname).toBe(path);
    await expect(side.locator('a[aria-current="page"]')).toHaveAttribute('href', path);
  }
  /** Where the desk is, px (the parallax layer). */
  const deskX = () =>
    page.evaluate(() => {
      const v = getComputedStyle(document.querySelector('[data-camera]')!).translate;
      return v === 'none' ? 0 : parseFloat(v);
    });

  // Dashboard → Sources: down the list, so the boards travel left and the
  // desk follows by about a tenth.
  const desk0 = await deskX();
  await link('Sources').click();
  await bothThere('/', '/settings/sources');
  await scrub('1-dashboard-sources', [0, 140, 250, 330, 420, 560]);
  const [oldX, newX] = await page.evaluate(() =>
    [...document.querySelectorAll('main .felt')].map((el) => new DOMMatrix(getComputedStyle(el).transform).m41),
  );
  expect(oldX).toBeLessThan(-200);
  expect(newX).toBeLessThan(5);
  await play();
  await landed('/settings/sources', 'Sources');
  const desk1 = await deskX();
  expect(desk1).toBeLessThan(desk0 - 100);

  // Sources → Security, then up the list to Appearance (the other way).
  await link('Security').click();
  await scrub('2-sources-security', [250]);
  await play();
  await landed('/settings/security', 'Security');
  await link('Appearance').click();
  await bothThere('/settings/security', '/settings/appearance');
  await freeze(250);
  const [secX, appX] = await page.evaluate(() =>
    ['/settings/security', '/settings/appearance'].map(
      (p) => new DOMMatrix(getComputedStyle(document.querySelector(`main .felt[data-page="${p}"]`)!).transform).m41,
    ),
  );
  expect(secX).toBeGreaterThan(200);
  expect(appX).toBeLessThan(-200);
  await scrub('3-security-appearance', [250]);
  await play();
  await landed('/settings/appearance', 'Appearance');

  // Browser back slides too, in the right direction (Security is further down).
  await page.evaluate(
    () =>
      new Promise<void>((r) => {
        addEventListener('popstate', () => setTimeout(r, 0), { once: true });
        history.back();
      }),
  );
  await bothThere('/settings/appearance', '/settings/security');
  await scrub('4-back-to-security', [280]);
  expect(await page.locator('main .felt[data-page="/settings/appearance"]').evaluate((el) => new DOMMatrix(getComputedStyle(el).transform).m41)).toBeLessThan(-200);
  await play();
  await landed('/settings/security', 'Security');

  // A second click mid-slide: freeze the first slide part way, click again;
  // the camera carries on from where it was to the latest page.
  await link('Dashboard').click();
  await freeze(220);
  await page.screenshot({ path: join(SHOTS, 'slide-5-interrupt-0.png') });
  await link('Sources').click();
  await scrub('5-interrupt', [120, 280, 560]);
  await play();
  await landed('/settings/sources', 'Sources');

  // The same in real time, clicking fast through three pages.
  await link('Appearance').click();
  await page.waitForTimeout(150);
  await link('Dashboard').click();
  await page.waitForTimeout(120);
  await link('Security').click();
  await landed('/settings/security', 'Security');

  // Back while a sheet is open: the sheet folds into its box first, then the
  // page slides.
  await link('Dashboard').click();
  await expect(pages).toHaveCount(1);
  const box = await demoBox(page);
  await box.click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await page.evaluate(() => history.back());
  await expect(dialog).toHaveAttribute('data-phase', 'folding');
  await expect(pages).toHaveCount(1);
  await expect(dialog).toBeHidden();
  await landed('/settings/security', 'Security');

  // Minimal: a short nudge and crossfade. Reduced motion: a 150 ms crossfade.
  await link('Dashboard').click();
  await expect(pages).toHaveCount(1);
  await setStyle(page, 'minimal');
  await link('Sources').click();
  const longest = () =>
    page.evaluate(() =>
      Math.max(0, ...document.getAnimations().map((a) => Number(a.effect?.getComputedTiming().endTime ?? 0))),
    );
  expect(await longest()).toBeLessThanOrEqual(220);
  await scrub('6-minimal', [100]);
  await play();
  await landed('/settings/sources', 'Sources');
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await expect(page.locator('html')).toHaveAttribute('data-motion', 'reduce');
  await link('Dashboard').click();
  expect(await longest()).toBeLessThanOrEqual(150);
  await scrub('7-reduced', [75]);
  await play();
  await expect(pages).toHaveCount(1);
  await landed('/', (await page.locator('main h1').textContent()) ?? '');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await setStyle(page, 'papercraft');
});

test('sheet: close during unfold, live lines, load older, skipped lines', async ({ page }) => {
  test.setTimeout(150_000);
  await login(page);
  const box = await demoBox(page, 'loghub-demo-web');
  const dialog = page.getByRole('dialog');

  // Esc about 100 ms into the unfold: it finishes, folds back, and the box is
  // back in its slot with focus.
  await box.click();
  await page.waitForTimeout(100);
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(box).toBeVisible();
  await expect(box).not.toHaveAttribute('data-out');
  await expect(box).toBeFocused();

  await box.click();
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  const list = dialog.locator('.ll');
  const follow = dialog.getByRole('button', { name: 'Follow' });
  const count = async () => Number((await dialog.locator('.sheet-foot .num').textContent())?.match(/\d+/)?.[0]);
  /** Id of the row 100 px below the top of the list. */
  const rowAt = () =>
    list.evaluate((el) => {
      const y = el.getBoundingClientRect().top + 100;
      const row = [...el.querySelectorAll('[data-line]')].find((li) => {
        const b = li.getBoundingClientRect();
        return b.top <= y && b.bottom > y;
      });
      return row?.getAttribute('data-line') ?? null;
    });
  const noDuplicates = async () => {
    const ids = await list.evaluate((el) => [...el.querySelectorAll('[data-line]')].map((li) => li.getAttribute('data-line')));
    expect(new Set(ids).size, 'duplicate line ids').toBe(ids.length);
  };

  // The Follow toggle is not undone by the next scroll event at the bottom.
  await expect(follow).toHaveAttribute('aria-pressed', 'true');
  await follow.click();
  await expect(follow).toHaveAttribute('aria-pressed', 'false');
  await list.evaluate((el) => el.dispatchEvent(new Event('scroll')));
  await page.waitForTimeout(1500);
  await expect(follow).toHaveAttribute('aria-pressed', 'false');

  // Scrolled up, new lines arrive below without moving what is being read.
  await follow.click();
  await expect(follow).toHaveAttribute('aria-pressed', 'true');
  await page.waitForTimeout(300);
  await list.evaluate((el) => {
    el.scrollTop = el.scrollHeight - el.clientHeight - 200;
  });
  await expect(follow).toHaveAttribute('aria-pressed', 'false');
  let before = await rowAt();
  const n0 = await count();
  await expect.poll(count, { timeout: 15_000 }).toBeGreaterThan(n0);
  expect(await rowAt()).toBe(before);
  await noDuplicates();

  // "Load older" prepends lines and keeps the reading position.
  await list.evaluate((el) => {
    el.scrollTop = 0;
  });
  await page.waitForTimeout(200);
  before = await rowAt();
  const n1 = await count();
  await dialog.getByRole('button', { name: 'Load older lines' }).click();
  await expect.poll(count, { timeout: 10_000 }).toBeGreaterThan(n1);
  await page.waitForTimeout(200);
  expect(await rowAt()).toBe(before);
  await noDuplicates();

  // A burst above the live rate shows "+N more"; "Show them" fetches them.
  const more = dialog.locator('.sheet-more');
  await expect(more).toBeVisible({ timeout: 45_000 });
  await expect(box).toContainText(/\+\d+ more/);
  const n2 = await count();
  // The demo keeps bursting, so a fresh "+N more" may follow the cleared one
  // within milliseconds. Record whether the notice left the DOM at any moment
  // after the click instead of polling for it to stay hidden.
  await dialog.evaluate((d) => {
    const w = window as unknown as { __moreCleared: boolean };
    w.__moreCleared = false;
    const seen = new MutationObserver(() => {
      if (!d.querySelector('.sheet-more')) {
        w.__moreCleared = true;
        seen.disconnect();
      }
    });
    seen.observe(d, { childList: true, subtree: true });
  });
  await more.getByRole('button', { name: 'Show them' }).click();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __moreCleared: boolean }).__moreCleared)).toBe(true);
  expect(await count()).toBeGreaterThan(n2);
  await noDuplicates();

  await foldBack(page, dialog, box);
});

test('tray: fold a guest tray shut and open it again', async ({ page }) => {
  test.setTimeout(150_000);
  await login(page);
  await setStyle(page, 'papercraft');
  await demoBox(page);
  await page.mouse.move(120, 860);
  await settle(page);

  const tray = (name: string) =>
    page.locator('section.tray').filter({ has: page.locator('.tray-label-name', { hasText: new RegExp(`^${name}$`) }) });
  const label = (name: string) => tray(name).locator('.tray-label');
  /** Pauses every animation at `t` ms and waits until that frame is on screen. */
  const freeze = (t: number) =>
    page.evaluate(
      (t) =>
        new Promise<void>((r) => {
          for (const a of document.getAnimations()) {
            a.pause();
            a.currentTime = t;
          }
          requestAnimationFrame(() => requestAnimationFrame(() => r()));
        }),
      t,
    );
  const play = () => page.evaluate(() => document.getAnimations().forEach((a) => a.play()));
  /** Freezes every animation at each time in turn and takes a picture of the tray. */
  async function scrub(name: string, times: number[], clip?: Locator) {
    for (const t of times) {
      await freeze(t);
      await page.screenshot({ path: join(SHOTS, `tray-${name}-${t}.png`), ...(clip ? { clip: (await clip.boundingBox())! } : {}) });
    }
  }
  const longest = () =>
    page.evaluate(() =>
      Math.max(0, ...document.getAnimations().map((a) => Number(a.effect?.getComputedTiming().endTime ?? 0))),
    );
  const floorOf = (name: string) => tray(name).locator('[data-floor]');
  async function isShut(name: string) {
    await expect(tray(name)).toHaveClass(/is-shut/);
    await expect(label(name)).toHaveAttribute('aria-expanded', 'false');
    const floor = floorOf(name);
    await expect(floor).toBeHidden();
    await expect(floor).toHaveAttribute('inert', '');
    expect(await label(name).getAttribute('aria-controls')).toBe(await floor.getAttribute('id'));
    expect(await tray(name).locator('[data-box], .tray-note').count()).toBeGreaterThan(0);
    for (const el of await tray(name).locator('[data-box], .tray-note').all()) await expect(el).toBeHidden();
    await expect(label(name)).toBeFocused();
  }
  async function isOpen(name: string) {
    await expect(tray(name)).not.toHaveClass(/is-shut|is-moving/);
    await expect(label(name)).toHaveAttribute('aria-expanded', 'true');
    const floor = floorOf(name);
    await expect(floor).toBeVisible();
    await expect(floor).not.toHaveAttribute('inert', '');
    const items = await tray(name).locator('[data-box], .tray-note').all();
    expect(items.length).toBeGreaterThan(0);
    for (const el of items) {
      await expect(el).toBeVisible();
      expect(await el.evaluate((e) => [getComputedStyle(e).opacity, getComputedStyle(e).translate])).toEqual(['1', 'none']);
    }
    expect(await tray(name).locator('[data-tray-body]').evaluate((e) => e.getAnimations().length)).toBe(0);
    await expect(label(name)).toBeFocused();
  }

  // docker-main: the flaps fold over the boxes, the box flattens, the tape goes on.
  const dm = tray('docker-main');
  await dm.scrollIntoViewIfNeeded();
  await label('docker-main').click();
  await scrub('docker-main-close', [0, 100, 200, 290, 360, 440, 520, 640]);
  await play();
  await isShut('docker-main');
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'tray-docker-main-shut.png') });

  // ...and open again: tape off, up, flaps out, boxes drop in.
  await label('docker-main').click();
  await scrub('docker-main-open', [0, 60, 140, 230, 300, 380, 460, 560, 700]);
  await play();
  await isOpen('docker-main');

  // A tray with only a note (nginx-proxy) and a stopped one (win-test).
  for (const name of ['nginx-proxy', 'win-test']) {
    await tray(name).scrollIntoViewIfNeeded();
    await label(name).click();
    await scrub(`${name}-close`, [200, 400, 640]);
    await play();
    await isShut(name);
  }
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'tray-notes-shut.png') });
  for (const name of ['nginx-proxy', 'win-test']) {
    await label(name).click();
    await scrub(`${name}-open`, [250, 400]);
    await play();
    await isOpen(name);
  }

  // Toggled again mid-move: it turns back from where it is.
  await dm.scrollIntoViewIfNeeded();
  await label('docker-main').click();
  await freeze(330);
  await page.screenshot({ path: join(SHOTS, 'tray-reverse-0.png') });
  await label('docker-main').click();
  await scrub('reverse', [60, 160, 320]);
  await play();
  await isOpen('docker-main');
  // The same in real time: shut, open, shut fast; then open.
  await label('docker-main').click();
  await page.waitForTimeout(120);
  await label('docker-main').click();
  await page.waitForTimeout(90);
  await label('docker-main').click();
  await isShut('docker-main');
  await label('docker-main').click();
  await page.waitForTimeout(200);
  await label('docker-main').click();
  await page.waitForTimeout(150);
  await label('docker-main').click();
  await isOpen('docker-main');

  // Live updates while the tray moves do not break it, and a box still unfolds.
  const box = await demoBox(page);
  await box.click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toHaveAttribute('data-phase', 'open');
  await foldBack(page, dialog, box);

  // Minimal: a short height and opacity collapse.
  await setStyle(page, 'minimal');
  await tray('docker-main').scrollIntoViewIfNeeded();
  await label('docker-main').click();
  expect(await longest()).toBeLessThanOrEqual(240);
  await scrub('minimal-close', [110], tray('docker-main'));
  await play();
  await isShut('docker-main');
  await page.screenshot({ path: join(SHOTS, 'tray-minimal-shut.png') });
  await label('docker-main').click();
  expect(await longest()).toBeLessThanOrEqual(240);
  await play();
  await isOpen('docker-main');

  // Reduced motion: a 150 ms fade, nothing moves.
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await setStyle(page, 'papercraft');
  await expect(page.locator('html')).toHaveAttribute('data-motion', 'reduce');
  await label('docker-main').click();
  expect(await longest()).toBeLessThanOrEqual(150);
  await scrub('reduced-close', [75]);
  await play();
  await isShut('docker-main');
  await label('docker-main').click();
  expect(await longest()).toBeLessThanOrEqual(150);
  await play();
  await isOpen('docker-main');
  await page.emulateMedia({ reducedMotion: 'no-preference' });

  // Phone width.
  await page.setViewportSize({ width: 390, height: 844 });
  await setStyle(page, 'papercraft');
  await tray('docker-main').scrollIntoViewIfNeeded();
  await label('docker-main').click();
  await scrub('phone-close', [200, 360]);
  await play();
  await isShut('docker-main');
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await page.screenshot({ path: join(SHOTS, 'tray-phone-shut.png') });
  await label('docker-main').click();
  await scrub('phone-open', [300]);
  await play();
  await isOpen('docker-main');
});

test('pinned notes and stamped names', async ({ page }) => {
  await login(page);
  await setStyle(page, 'papercraft');
  await demoBox(page);
  await page.mouse.move(120, 860);
  await settle(page);
  const tray = (name: string) =>
    page.locator('section.tray').filter({ has: page.locator('.tray-label-name', { hasText: new RegExp(`^${name}$`) }) });

  // The notes in the trays are pinned slips; the link in one still works by keyboard.
  const notes = page.locator('.trays');
  for (const name of ['nginx-proxy', 'win-test']) {
    const note = tray(name).locator('.tray-note');
    await expect(note).toBeVisible();
    await expect(note.locator('.note-pin')).toBeVisible();
  }
  const link = tray('nginx-proxy').getByRole('link', { name: 'add a collector' });
  await link.focus();
  await expect(link).toBeFocused();
  await expect(link).toHaveAttribute('href', '/settings/sources');
  await tray('nginx-proxy').scrollIntoViewIfNeeded();
  await page.screenshot({ path: join(SHOTS, 'notes-pinned.png') });
  await contrast(page, '.trays');
  await texturedContrast(page, '.tray-note');
  await texturedContrast(page, '.tray.is-small:not(.is-stopped) .tray-head');
  await texturedContrast(page, '.tray.is-stopped .tray-head');

  // The name on a postage stamp; a stopped guest's is postmarked, and the
  // status is still there as text.
  const label = tray('win-test').locator('.tray-label');
  await expect(label).toHaveAccessibleName('win-test');
  await expect(tray('win-test').locator('.postmark')).toBeVisible();
  await expect(tray('win-test').locator('.tray-stamp')).toHaveText('stopped');
  await expect(tray('docker-main').locator('.postmark')).toHaveCount(0);
  await tray('win-test').screenshot({ path: join(SHOTS, 'stamp-stopped.png') });
  await tray('docker-main').locator('.tray-head').screenshot({ path: join(SHOTS, 'stamp-running.png') });
  // Hovered (lifted off the glue a little) and focused.
  await label.hover();
  await page.waitForTimeout(200);
  await tray('win-test').screenshot({ path: join(SHOTS, 'stamp-hover.png') });
  await label.focus();
  await page.keyboard.press('Shift+Tab');
  await page.keyboard.press('Tab');
  await expect(label).toBeFocused();
  await tray('win-test').screenshot({ path: join(SHOTS, 'stamp-focus.png') });

  // A notice on the felt; when it no longer applies it is pulled off.
  const search = page.getByPlaceholder('container, stack or guest');
  await search.fill('zzzz-no-such-thing');
  const empty = page.locator('.board-empty');
  await expect(empty).toBeVisible();
  await settle(page);
  await page.screenshot({ path: join(SHOTS, 'notes-board-empty.png') });
  await contrast(page, '.board-empty');
  await search.fill('');
  const anims = await empty.evaluate((e) => e.getAnimations().map((a) => Number(a.effect?.getComputedTiming().endTime ?? 0)));
  expect(anims.length).toBeGreaterThan(0);
  expect(Math.max(...anims)).toBeLessThanOrEqual(320);
  await page.evaluate(() => {
    // The pin's own transition too: it comes out in the first part.
    for (const a of document.querySelector('.board-empty')!.getAnimations({ subtree: true })) {
      a.pause();
      a.currentTime = 200;
    }
  });
  await page.screenshot({ path: join(SHOTS, 'notes-unpin-200.png') });
  await page.evaluate(() => document.querySelector('.board-empty')!.getAnimations({ subtree: true }).forEach((a) => a.play()));
  await expect(empty).toHaveCount(0);
  await expect(notes.locator('[data-box]').first()).toBeVisible();

  // Reduced motion: a short fade, nothing moves.
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-motion', 'reduce');
  await search.fill('zzzz-no-such-thing');
  await expect(empty).toBeVisible();
  await search.fill('');
  const fade = await empty.evaluate((e) =>
    e.getAnimations().map((a) => [Number(a.effect?.getComputedTiming().endTime ?? 0), JSON.stringify((a.effect as KeyframeEffect).getKeyframes())]),
  );
  expect(fade.length).toBeGreaterThan(0);
  for (const [ms, frames] of fade) {
    expect(Number(ms)).toBeLessThanOrEqual(150);
    expect(String(frames)).not.toMatch(/transform|translate/);
  }
  await expect(empty).toHaveCount(0);
  await page.emulateMedia({ reducedMotion: 'no-preference' });
});

test('api page: tokens, docs, try it, examples', async ({ page, context, playwright, baseURL }) => {
  test.setTimeout(150_000);
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  // A bare client with no session cookie: only the token speaks for it.
  const bare = await playwright.request.newContext({ baseURL, ignoreHTTPSErrors: true });
  const asToken = (path: string, token: string) => bare.get(path, { headers: { Authorization: `Bearer ${token}` } });
  const pages = page.locator('main .felt');
  const side = page.getByRole('navigation', { name: 'Main' });
  const h1 = page.getByRole('heading', { level: 1, name: 'API' });
  /**
   * The whole page and some of its parts. A capture taller than the window
   * draws the fixed layers (vignette, grain) over the first screen only, so
   * the window is made as tall as the page first.
   */
  async function shootPage(name: string, parts: [Locator, string][]) {
    const size = page.viewportSize()!;
    await page.setViewportSize({ width: size.width, height: await page.evaluate(() => document.documentElement.scrollHeight) });
    await settle(page);
    await page.screenshot({ path: join(SHOTS, `${name}.png`) });
    for (const [el, part] of parts) await el.screenshot({ path: join(SHOTS, `${name}-${part}.png`) });
    await page.setViewportSize(size);
  }

  await login(page);
  await setStyle(page, 'papercraft');
  await demoBox(page);

  // The sidebar slides to the API page.
  await side.getByRole('link', { name: 'API', exact: true }).click();
  await expect(pages).toHaveCount(2);
  await expect(pages).toHaveCount(1);
  await expect(h1).toBeFocused();
  expect(new URL(page.url()).pathname).toBe('/connect');

  // A read:metrics token: its secret shows once, on the ticket, and copies.
  await page.getByRole('button', { name: 'New token' }).click();
  const dlg = page.getByRole('dialog');
  const name = `Widget ${Date.now()}`;
  await dlg.getByLabel('Name').fill(name);
  await expect(dlg.getByRole('checkbox', { name: /read:metrics/ })).toBeChecked();
  for (const s of ['read:logs', 'read:integrations', 'admin']) await expect(dlg.getByRole('checkbox', { name: new RegExp(s) })).not.toBeChecked();
  await dlg.getByRole('button', { name: 'Make token' }).click();
  const secret = ((await dlg.locator('#nt-secret').textContent()) ?? '').trim();
  expect(secret).toMatch(/^lht_[A-Za-z0-9_-]{43}$/);
  await dlg.getByRole('button', { name: 'Copy' }).click();
  await expect(dlg.getByRole('button', { name: 'Copied' })).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(secret);
  await dlg.getByRole('button', { name: 'Done' }).click();
  await expect(dlg).toBeHidden();
  await expect(page.locator('.api-tokens')).toContainText(name);
  await expect(page.locator('.api-tokens')).not.toContainText(secret);

  // The token reads metrics, and nothing it was not given.
  const ok = await asToken('/api/v1/summary', secret);
  expect(ok.status()).toBe(200);
  expect(await ok.json()).toMatchObject({ guests: expect.any(Object), containers: expect.any(Object), errors_1h: expect.any(Number) });
  expect((await asToken('/api/v1/logs/search', secret)).status()).toBe(403);
  expect((await bare.get('/api/v1/summary')).status()).toBe(401);

  // Examples: six tabs, each with the scope, the certificate note and the
  // token just made in place of the placeholder.
  const ex = page.locator('.api-examples');
  const tabs = ex.getByRole('tab');
  await expect(tabs).toHaveText(['Home Assistant', 'Homepage', 'Glance', 'Homarr / Dashy', 'Prometheus / Grafana', 'KDE Plasma / scripts']);
  await expect(ex.locator('.ex-intro')).toContainText(name);
  const certNote: Record<string, string> = {
    'Home Assistant': 'verify_ssl: false',
    Homepage: 'does not check certificates',
    Glance: 'allow-insecure: true',
    'Homarr / Dashy': 'allowInsecure: true',
    'Prometheus / Grafana': 'insecure_skip_verify: true',
    'KDE Plasma / scripts': 'curl -N',
  };
  for (const [label, needle] of Object.entries(certNote)) {
    await ex.getByRole('tab', { name: label }).click();
    await expect(ex.getByRole('tab', { name: label })).toHaveAttribute('aria-selected', 'true');
    const panel = ex.getByRole('tabpanel', { name: label });
    await expect(panel).toBeVisible();
    await expect(ex.getByRole('tabpanel')).toHaveCount(1);
    await expect(panel.locator('.ex-stamp')).toHaveText('read:metrics');
    await expect(panel.locator('.ex-tls')).toContainText(/certificate/i);
    await expect(panel.locator('.ex-code').first()).toBeVisible();
    await expect(panel).toContainText(needle);
    await expect(panel).toContainText(secret);
    await expect(panel).not.toContainText('YOUR_TOKEN');
  }
  // Arrow keys move along the tabs.
  await ex.getByRole('tab', { name: 'KDE Plasma / scripts' }).press('ArrowRight');
  await expect(ex.getByRole('tab', { name: 'Home Assistant' })).toBeFocused();
  await expect(ex.getByRole('tab', { name: 'Home Assistant' })).toHaveAttribute('aria-selected', 'true');
  await ex.getByRole('button', { name: 'Copy secrets.yaml' }).click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`# secrets.yaml, next to configuration.yaml. Token scope: read:metrics.\nloghub_auth: "Bearer ${secret}"\n`);

  // Glance: three layouts to choose from, each copied as it is shown.
  const shootFolder = async (file: string) => {
    // The top of the folder: the chooser and the start of the config.
    const size = page.viewportSize()!;
    await page.setViewportSize({ width: size.width, height: await page.evaluate(() => document.documentElement.scrollHeight) });
    await settle(page);
    const box = (await ex.locator('.folder').boundingBox())!;
    await page.screenshot({ path: join(SHOTS, file), clip: { x: box.x - 16, y: box.y - 16, width: box.width + 32, height: Math.min(box.height + 32, 1100) } });
    await page.setViewportSize(size);
  };
  const clip = () => page.evaluate(() => navigator.clipboard.readText());
  await ex.getByRole('tab', { name: 'Glance' }).click();
  const glance = ex.getByRole('tabpanel', { name: 'Glance' });
  const layout = (n: string) => glance.getByRole('radio', { name: n, exact: true });
  await expect(glance.getByRole('radio')).toHaveCount(3);
  await expect(layout('All guests')).toBeChecked();
  await expect(glance.locator('.ex-when')).toContainText('The full picture in one place.');
  await glance.getByRole('button', { name: 'Copy glance.yml' }).click();
  const copyA = await clip();
  expect(copyA).toContain('variant A: one widget, all guests');
  expect(copyA).toContain('/api/v1/guests\n');
  expect(copyA).toContain('collapse-after: 6');
  expect(copyA).toContain(`Authorization: Bearer ${secret}`);
  expect(copyA).not.toContain('${');

  // One per guest: the hub's guests to pick, all but removed ones at first.
  const listed = ((await (await asToken('/api/v1/guests', secret)).json()) as { guests: { id: string; name: string; removed: boolean }[] }).guests;
  const live = listed.filter((g) => !g.removed);
  expect(live.length, 'the dev stack needs two guests').toBeGreaterThanOrEqual(2);
  await layout('One per guest').check();
  const boxes = glance.locator('.ex-guests').getByRole('checkbox');
  const guestBox = (n: string) =>
    glance.locator('.ex-guest', { has: page.getByText(n, { exact: true }) }).getByRole('checkbox');
  await expect(boxes).toHaveCount(listed.length);
  for (const g of listed) {
    const box = guestBox(g.name);
    if (g.removed) await expect(box).not.toBeChecked();
    else await expect(box).toBeChecked();
  }
  await expect(glance.locator('.ex-guest-kind').first()).toHaveText(/^(VM \d+|LXC \d+|host)(, removed)?$/);
  const anchors = (y: string) => y.match(/^- &loghub-guest$/gm)?.length ?? 0;
  const merges = (y: string) => y.match(/^- <<: \*loghub-guest$/gm)?.length ?? 0;
  await glance.getByRole('button', { name: 'Copy glance.yml' }).click();
  const copyAll = await clip();
  expect(copyAll).not.toBe(copyA);
  expect(anchors(copyAll)).toBe(1);
  expect(merges(copyAll)).toBe(live.length - 1);
  for (const g of live) expect(copyAll).toContain(`/api/v1/guests/${g.id}\n`);
  // Pick fewer: the copied config follows.
  const [drop, keep] = [...live].sort((a, b) => a.name.localeCompare(b.name));
  await guestBox(drop.name).uncheck();
  await expect(glance.locator('.ex-code')).not.toContainText(drop.id);
  await glance.getByRole('button', { name: 'Copy glance.yml' }).click();
  const copyFewer = await clip();
  expect(merges(copyFewer)).toBe(live.length - 2);
  expect(copyFewer).not.toContain(drop.id);
  expect(copyFewer).toContain(`/api/v1/guests/${keep.id}\n`);
  await contrast(page, '.api-examples');
  await glance.locator('.ex-layouts').scrollIntoViewIfNeeded();
  await texturedContrast(page, '.folder');

  // Compact, chosen with the keyboard.
  await layout('One per guest').press('ArrowRight');
  await expect(layout('Compact')).toBeChecked();
  await expect(glance.locator('.ex-guests')).toHaveCount(0);
  await glance.getByRole('button', { name: 'Copy glance.yml' }).click();
  const copyC = await clip();
  expect(copyC).toContain('variant C: compact');
  expect(copyC).toContain('top: 3');
  expect(copyC).not.toBe(copyA);
  // Only the layout is remembered; the token never goes into storage.
  expect(await page.evaluate(() => localStorage.getItem('loghub.glanceLayout'))).toBe('compact');
  expect(await page.evaluate(() => JSON.stringify({ ...localStorage }))).not.toContain(secret);
  await ex.getByRole('tab', { name: 'Home Assistant' }).click();

  // The reference: grouped by tag, Try it on the summary prints its JSON.
  const docs = page.locator('.api-docs');
  const card = (path: string) => docs.locator('details.op', { has: page.locator('code.op-path', { hasText: new RegExp(`^${path.replace(/[{}]/g, '\\$&')}$`) }) });
  await expect(docs.locator('.docs-tab-name')).toHaveText(['summary', 'guests', 'logs', 'history', 'stream', 'prometheus', 'tokens', 'settings', 'schemas']);
  const summary = card('/api/v1/summary');
  await summary.locator('summary').click();
  await expect(summary.locator('.op-scope')).toHaveText('read:metrics');
  await summary.getByRole('button', { name: 'Try it' }).click();
  const receipt = summary.locator('[data-try-result]');
  await expect(receipt).toContainText('HTTP 200 OK');
  await expect(receipt).toContainText('application/json');
  const shown = JSON.parse((await receipt.locator('.receipt-body').textContent()) ?? '');
  expect(shown).toMatchObject({ guests: expect.any(Object), containers: expect.any(Object), collectors: expect.any(Object) });

  // History without its guest/source: the hub's 400 comes back as it is. The
  // browser logs that 400 as a console error; it is expected here.
  const history = card('/api/v1/metrics/history');
  await history.locator('summary').click();
  await expect(history.locator('.op-desc')).toContainText('one guest or one source, oldest first.');
  await history.getByRole('button', { name: 'Try it' }).click();
  await expect(history.locator('[data-try-result]')).toContainText('HTTP 400 Bad Request');
  await expect(history.locator('.receipt-body')).toContainText('"error"');
  const bad400 = errors.findIndex((e) => /Failed to load resource: the server responded with a status of 400/.test(e));
  expect(bad400).toBeGreaterThanOrEqual(0);
  errors.splice(bad400, 1);
  await history.locator('summary').click();

  // A path parameter left empty is asked for, not sent.
  const guest = card('/api/v1/guests/{id}');
  await guest.locator('summary').click();
  await guest.getByRole('button', { name: 'Try it' }).click();
  await expect(guest.locator('.op-out')).toContainText('Fill in id first.');
  await guest.locator('summary').click();

  // The stream shows its first three events, then stops.
  const stream = card('/api/v1/stream');
  await stream.locator('summary').click();
  await stream.getByRole('button', { name: 'Try it' }).click();
  await expect(stream.locator('.receipt-note')).toHaveText('Stopped after 3 events.', { timeout: 25_000 });
  await expect(stream.locator('.receipt-events > li')).toHaveCount(3);
  await expect(stream.locator('.receipt-ev').first()).toHaveText('event: summary');
  await stream.locator('summary').click();

  // A schema link opens that schema's card.
  await summary.getByRole('link', { name: 'SummaryView' }).click();
  await expect(docs.locator('#schema-SummaryView')).toHaveAttribute('open', '');
  await expect(docs.locator('#schema-SummaryView')).toContainText('errors_1h');
  await docs.locator('#schema-SummaryView summary').click();

  // Pictures and contrast, Papercraft.
  await page.mouse.move(120, 860);
  await shootPage('api-papercraft', [
    [ex, 'examples'],
    [summary, 'try'],
  ]);
  await contrast(page, '.api-examples');
  await contrast(page, '.api-docs');
  // The textured check measures what is on screen: one part at a time.
  await ex.locator('.folder-body:not([hidden])').scrollIntoViewIfNeeded();
  await texturedContrast(page, '.folder');
  await docs.locator('.docs-intro').scrollIntoViewIfNeeded();
  await texturedContrast(page, '.docs-intro');
  await summary.scrollIntoViewIfNeeded();
  await texturedContrast(page, '#op-summary_handler');

  // Minimal: the same page, plain.
  await side.getByRole('link', { name: 'Dashboard', exact: true }).click();
  await expect(pages).toHaveCount(1);
  await setStyle(page, 'minimal');
  await side.getByRole('link', { name: 'API', exact: true }).click();
  await expect(h1).toBeFocused();
  await expect(ex.locator('.ex-intro')).toContainText('YOUR_TOKEN');
  await ex.getByRole('tab', { name: 'Glance' }).click();
  await expect(glance.getByRole('radio', { name: 'Compact', exact: true })).toBeChecked();
  await expect(glance.locator('.ex-code')).toContainText('Authorization: Bearer YOUR_TOKEN');
  await layout('One per guest').check();
  await expect(boxes).toHaveCount(listed.length);
  await contrast(page, '.api-examples');
  await layout('Compact').check();
  await ex.getByRole('tab', { name: 'Prometheus / Grafana' }).click();
  await expect(ex.getByRole('tabpanel', { name: 'Prometheus / Grafana' })).toContainText('credentials: "YOUR_TOKEN"');
  await summary.locator('summary').click();
  await summary.getByRole('button', { name: 'Try it' }).click();
  await expect(summary.locator('[data-try-result]')).toContainText('HTTP 200 OK');
  await shootPage('api-minimal', [
    [ex, 'examples'],
    [summary, 'try'],
  ]);
  await contrast(page, '.api-examples');
  await contrast(page, '.api-docs');

  // A broader token never goes into the examples.
  await page.getByRole('button', { name: 'New token' }).click();
  const broad = `Broad ${Date.now()}`;
  await dlg.getByLabel('Name').fill(broad);
  await dlg.getByRole('checkbox', { name: /read:logs/ }).check();
  await dlg.getByRole('button', { name: 'Make token' }).click();
  const broadSecret = ((await dlg.locator('#nt-secret').textContent()) ?? '').trim();
  expect(broadSecret).toMatch(/^lht_/);
  await dlg.getByRole('button', { name: 'Done' }).click();
  await expect(ex.locator('.ex-intro')).toContainText('Widgets only need read:metrics — make a separate token for them.');
  await expect(ex).not.toContainText(broadSecret);
  await expect(ex.getByRole('tabpanel')).toContainText('YOUR_TOKEN');
  page.once('dialog', (d) => void d.accept());
  await page.getByRole('button', { name: `Revoke ${broad}` }).click();
  await expect(page.getByRole('button', { name: `Revoke ${broad}` })).toHaveCount(0);

  // Revoked, the token is refused at once.
  page.once('dialog', (d) => void d.accept());
  await page.getByRole('button', { name: `Revoke ${name}` }).click();
  await expect(page.getByRole('button', { name: `Revoke ${name}` })).toHaveCount(0);
  expect((await asToken('/api/v1/summary', secret)).status()).toBe(401);
  await bare.dispose();

  await side.getByRole('link', { name: 'Dashboard', exact: true }).click();
  await expect(pages).toHaveCount(1);
  await setStyle(page, 'papercraft');

  // Pictures of the three Glance layouts, Papercraft, with the placeholder
  // (the token made above is gone from the page by now).
  await side.getByRole('link', { name: 'API', exact: true }).click();
  await expect(h1).toBeFocused();
  await ex.getByRole('tab', { name: 'Glance' }).click();
  await expect(glance.locator('.ex-code')).toContainText('Authorization: Bearer YOUR_TOKEN');
  await layout('All guests').check();
  await shootFolder('api-glance-a.png');
  await layout('One per guest').check();
  await expect(boxes).toHaveCount(listed.length);
  await guestBox(drop.name).uncheck();
  await shootFolder('api-glance-b.png');
  await layout('Compact').check();
  await shootFolder('api-glance-c.png');
  await layout('All guests').check();
  await side.getByRole('link', { name: 'Dashboard', exact: true }).click();
  await expect(pages).toHaveCount(1);
});
