/**
 * Seeded paper details: the creases and hand folds of a box, drawn from the
 * same seeded random source as the textures so they never change between loads.
 */

/** Small fast seeded PRNG (mulberry32). */
export function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export interface CrinkleOptions {
  /** Size the creases are laid out in, px; the image is stretched to fit. */
  w?: number;
  h?: number;
  /** Main creases; each may sprout a short branch. */
  count?: number;
  /** Multiplies every stroke's opacity. */
  strength?: number;
}

/**
 * Crinkle: the faint creases a sheet of paper picks up from being handled.
 * A crease is a thin dark valley line with a lit line beside it (on the side
 * facing the top-left key light for a valley, the other side for a ridge),
 * both fading out towards the ends. Pure and seeded, so a box always has the
 * same creases. Returns SVG markup.
 */
export function crinkleSvg(seed: number, opts: CrinkleOptions = {}): string {
  const { w = 360, h = 220, count = 6, strength = 1 } = opts;
  const r = rng((Math.imul(seed | 0, 0x9e3779b1) + 17) >>> 0);
  const f = (n: number) => n.toFixed(1);
  const defs: string[] = [];
  const paths: string[] = [];
  let id = 0;
  const crease = (x: number, y: number, ang: number, len: number, a: number) => {
    const dx = Math.cos(ang) * len;
    const dy = Math.sin(ang) * len;
    const x2 = x + dx;
    const y2 = y + dy;
    // a slight bow, as paper never creases quite straight
    const bow = (r() - 0.5) * len * 0.12;
    const cx = x + dx / 2 - (dy / len) * bow;
    const cy = y + dy / 2 + (dx / len) * bow;
    // unit normal pointing towards the light (up and to the left)
    let nx = -dy / len;
    let ny = dx / len;
    if (nx + ny > 0) {
      nx = -nx;
      ny = -ny;
    }
    const ridge = r() < 0.4;
    const peak = 0.25 + r() * 0.5;
    const g = `c${id++}`;
    defs.push(
      `<linearGradient id="${g}" gradientUnits="userSpaceOnUse" x1="${f(x)}" y1="${f(y)}" x2="${f(x2)}" y2="${f(y2)}">` +
        `<stop offset="0" stop-color="#fff" stop-opacity="0"/>` +
        `<stop offset="${(peak * 0.6).toFixed(2)}" stop-color="#fff" stop-opacity="${(0.55 + r() * 0.45).toFixed(2)}"/>` +
        `<stop offset="${peak.toFixed(2)}" stop-color="#fff" stop-opacity="1"/>` +
        `<stop offset="${(peak + (1 - peak) * 0.5).toFixed(2)}" stop-color="#fff" stop-opacity="${(0.4 + r() * 0.5).toFixed(2)}"/>` +
        `<stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient>` +
        `<mask id="m${g}" maskUnits="userSpaceOnUse" x="0" y="0" width="${w}" height="${h}">` +
        `<path d="M${f(x)} ${f(y)}Q${f(cx)} ${f(cy)} ${f(x2)} ${f(y2)}" stroke="url(#${g})" stroke-width="12" fill="none"/></mask>`,
    );
    const d = (ox: number, oy: number) =>
      `M${f(x + ox)} ${f(y + oy)}Q${f(cx + ox)} ${f(cy + oy)} ${f(x2 + ox)} ${f(y2 + oy)}`;
    const lit = ridge ? 1 : -1;
    const dark = (0.08 + r() * 0.05) * a * strength;
    const light = (0.2 + r() * 0.18) * a * strength;
    paths.push(
      `<g mask="url(#m${g})" fill="none" stroke-linecap="round">` +
        `<path d="${d(-nx * 0.6 * lit, -ny * 0.6 * lit)}" stroke="#3c2814" stroke-opacity="${dark.toFixed(3)}" stroke-width="0.9"/>` +
        `<path d="${d(nx * 0.7 * lit, ny * 0.7 * lit)}" stroke="#fff" stroke-opacity="${light.toFixed(3)}" stroke-width="1"/>` +
        // the facet on the shaded side of the crease, a broad faint wash
        `<path d="${d(-nx * 3 * lit, -ny * 3 * lit)}" stroke="#3c2814" stroke-opacity="${(dark * 0.3).toFixed(3)}" stroke-width="6"/>` +
        `</g>`,
    );
    return { x2, y2, cx, cy };
  };
  for (let i = 0; i < count; i++) {
    const x = r() * w;
    const y = r() * h;
    const ang = r() * Math.PI * 2;
    const len = (0.25 + r() * 0.45) * Math.hypot(w, h) * 0.5;
    const c = crease(x, y, ang, len, 1);
    if (r() < 0.55) {
      // a branch leaving the crease partway along
      const t = 0.3 + r() * 0.4;
      const bx = (1 - t) * (1 - t) * x + 2 * t * (1 - t) * c.cx + t * t * c.x2;
      const by = (1 - t) * (1 - t) * y + 2 * t * (1 - t) * c.cy + t * t * c.y2;
      crease(bx, by, ang + (r() < 0.5 ? 1 : -1) * (0.5 + r() * 0.7), len * (0.3 + r() * 0.3), 0.75);
    }
  }
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none">` +
    `<defs>${defs.join('')}</defs>${paths.join('')}</svg>`
  );
}

/**
 * How one box was folded by hand, seeded from its id: how far each layer
 * under the top flap sits out of line (px) and askew (deg), and where the
 * crease across the top flap runs (gradient angle, position in %), which
 * splits it into a lit plane and one turned away from the light.
 */
export function packet(seed: number): {
  ply: [number, number, number, number, number, number];
  crease: { angle: number; at: number };
} {
  const r = rng((Math.imul(seed | 0, 0x85ebca6b) + 99) >>> 0);
  const x1 = 1.5 + r() * 2;
  const y1 = 3 + r() * 1.5;
  const x2 = x1 + 1 + r() * 1.5;
  const y2 = y1 + 2.5 + r() * 1.5;
  return {
    ply: [x1, y1, (r() - 0.5) * 1, x2, y2, (r() - 0.5) * 1.4],
    crease: { angle: 78 + r() * 24, at: 54 + r() * 16 },
  };
}

/** `packet()` as CSS custom properties for a style attribute. */
export function packetVars(seed: number): string {
  const { ply, crease } = packet(seed);
  const [x1, y1, r1, x2, y2, r2] = ply.map((v) => v.toFixed(2));
  return (
    `--ply1-x:${x1}px;--ply1-y:${y1}px;--ply1-r:${r1}deg;--ply2-x:${x2}px;--ply2-y:${y2}px;--ply2-r:${r2}deg;` +
    `--crease-a:${crease.angle.toFixed(1)}deg;--crease-at:${crease.at.toFixed(1)}%`
  );
}

/** The crinkle as a CSS `url()` value, for a custom property. */
export function crinkleUrl(seed: number, opts?: CrinkleOptions): string {
  return `url("data:image/svg+xml,${encodeURIComponent(crinkleSvg(seed, opts))}")`;
}

/** The crinkle every folded box and its sheet share, seeded from the box id. */
export const boxCrinkle = (id: number): string => crinkleUrl(id, { w: 340, h: 210, count: 6, strength: 2.4 });
