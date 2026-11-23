/**
 * Papercraft materials, painted once on a canvas and cached as blob URLs.
 *
 * Every texture is drawn from a seeded random source, so it looks the same on
 * every load. They are exposed as CSS custom properties (`--tex-<name>`) on the
 * root element and used as plain background images: no live SVG or CSS
 * filters on any box. The only blur is baked into the table texture (the
 * background layer, out of focus like a shallow depth of field).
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

export type Renderer = (name: string) => Promise<Blob | null>;

/** Renders each texture at most once; later calls share the same URL. */
export function createTextureCache(render: Renderer, toUrl: (b: Blob) => string = (b) => URL.createObjectURL(b)) {
  const cache = new Map<string, Promise<string | null>>();
  const get = (name: string): Promise<string | null> => {
    let p = cache.get(name);
    if (!p) {
      p = render(name)
        .then((b) => (b ? toUrl(b) : null))
        .catch(() => null);
      cache.set(name, p);
    }
    return p;
  };
  /** Sets `--tex-<name>` on `root` for every texture that could be made. */
  const apply = async (root: HTMLElement, names: readonly string[]): Promise<number> => {
    let n = 0;
    for (const name of names) {
      const url = await get(name);
      if (url) {
        root.style.setProperty(`--tex-${name}`, `url("${url}")`);
        n++;
      }
      // Yield between textures so painting them never blocks a frame for long.
      await new Promise((r) => setTimeout(r, 0));
    }
    return n;
  };
  return { get, apply };
}

type Ctx = CanvasRenderingContext2D;
interface Spec {
  w: number;
  h: number;
  type?: string;
  draw(c: Ctx, r: () => number, w: number, h: number): void;
  /** Blur baked in after drawing, px. */
  blur?: number;
}

function fibres(c: Ctx, r: () => number, w: number, h: number, n: number, colour: () => string, len: [number, number], width = 0.6) {
  c.lineCap = 'round';
  for (let i = 0; i < n; i++) {
    const x = r() * w;
    const y = r() * h;
    const a = r() * Math.PI * 2;
    const l = len[0] + r() * (len[1] - len[0]);
    const bend = (r() - 0.5) * l * 0.6;
    c.strokeStyle = colour();
    c.lineWidth = width * (0.5 + r());
    // Draw wrapped copies so the tile repeats without seams.
    for (const dx of [-w, 0, w]) {
      for (const dy of [-h, 0, h]) {
        c.beginPath();
        c.moveTo(x + dx, y + dy);
        c.quadraticCurveTo(
          x + dx + Math.cos(a) * l * 0.5 - Math.sin(a) * bend,
          y + dy + Math.sin(a) * l * 0.5 + Math.cos(a) * bend,
          x + dx + Math.cos(a) * l,
          y + dy + Math.sin(a) * l,
        );
        c.stroke();
      }
    }
  }
}

function speckle(c: Ctx, r: () => number, w: number, h: number, n: number, colour: () => string, size: [number, number]) {
  for (let i = 0; i < n; i++) {
    c.fillStyle = colour();
    const s = size[0] + r() * (size[1] - size[0]);
    c.beginPath();
    c.arc(r() * w, r() * h, s, 0, Math.PI * 2);
    c.fill();
  }
}

function stitch(c: Ctx, vertical: boolean) {
  if (vertical) {
    c.translate(10, 0);
    c.rotate(Math.PI / 2);
  }
  const hole = (x: number) => {
    c.fillStyle = 'rgba(5,12,20,0.55)';
    c.beginPath();
    c.arc(x, 5, 1.5, 0, Math.PI * 2);
    c.fill();
  };
  hole(5);
  hole(19);
  c.save();
  c.translate(12, 5);
  c.rotate(-0.12);
  c.fillStyle = 'rgba(0,0,0,0.4)';
  c.beginPath();
  c.roundRect(-6.5, -0.6, 14, 3.6, 1.8);
  c.fill();
  c.fillStyle = '#d9a640';
  c.beginPath();
  c.roundRect(-7.5, -2, 14, 3.6, 1.8);
  c.fill();
  c.strokeStyle = 'rgba(120,80,20,0.55)';
  c.lineWidth = 0.6;
  for (let x = -5; x < 6; x += 2.2) {
    c.beginPath();
    c.moveTo(x, -1.8);
    c.lineTo(x + 1.4, 1.4);
    c.stroke();
  }
  c.fillStyle = 'rgba(255,236,190,0.6)';
  c.fillRect(-5.5, -1.4, 9, 0.7);
  c.restore();
}

/**
 * Things left on the table beside the board (thread spool, pencil, tape roll,
 * paper offcuts), placed where the sidebar leaves the table bare. They are
 * blurred with the table, so the shallow depth of field reads at a glance.
 */
function tableClutter(c: Ctx, r: () => number) {
  const shadow = (blur: number) => {
    c.shadowColor = 'rgba(10,5,0,0.55)';
    c.shadowBlur = blur;
    c.shadowOffsetX = 7;
    c.shadowOffsetY = 10;
  };
  const noShadow = () => {
    c.shadowColor = 'transparent';
    c.shadowBlur = 0;
    c.shadowOffsetX = 0;
    c.shadowOffsetY = 0;
  };
  // thread spool, seen from above
  c.save();
  c.translate(104, 392);
  shadow(14);
  c.fillStyle = '#c99d68';
  c.beginPath();
  c.arc(0, 0, 40, 0, Math.PI * 2);
  c.fill();
  noShadow();
  c.fillStyle = '#2e5f8a';
  c.beginPath();
  c.arc(0, 0, 31, 0, Math.PI * 2);
  c.fill();
  c.strokeStyle = 'rgba(255,255,255,0.18)';
  for (let rad = 14; rad < 31; rad += 2.2) {
    c.lineWidth = 0.8;
    c.beginPath();
    c.arc(0, 0, rad, 0, Math.PI * 2);
    c.stroke();
  }
  c.fillStyle = '#d8b07c';
  c.beginPath();
  c.arc(0, 0, 13, 0, Math.PI * 2);
  c.fill();
  c.fillStyle = '#2a1a0e';
  c.beginPath();
  c.arc(0, 0, 5, 0, Math.PI * 2);
  c.fill();
  c.restore();
  // a loose end of thread
  c.strokeStyle = '#3a6f9c';
  c.lineWidth = 1.6;
  c.beginPath();
  c.moveTo(134, 410);
  c.bezierCurveTo(170, 440, 120, 480, 168, 520);
  c.stroke();
  // pencil, lying at an angle
  c.save();
  c.translate(48, 760);
  c.rotate(-1.05);
  shadow(10);
  c.fillStyle = '#e8b430';
  c.fillRect(0, -9, 250, 18);
  noShadow();
  c.fillStyle = '#c99520';
  c.fillRect(0, 2, 250, 7);
  c.fillStyle = '#f6d35a';
  c.fillRect(0, -9, 250, 4);
  c.fillStyle = '#b9b9b4';
  c.fillRect(-22, -9, 22, 18);
  c.fillStyle = '#d98a8a';
  c.fillRect(-40, -9, 18, 18);
  c.fillStyle = '#e8c9a0';
  c.beginPath();
  c.moveTo(250, -9);
  c.lineTo(290, 0);
  c.lineTo(250, 9);
  c.fill();
  c.fillStyle = '#333';
  c.beginPath();
  c.moveTo(280, -2.4);
  c.lineTo(290, 0);
  c.lineTo(280, 2.4);
  c.fill();
  c.restore();
  // masking tape roll
  c.save();
  c.translate(150, 640);
  shadow(12);
  c.fillStyle = '#e4d6ad';
  c.beginPath();
  c.arc(0, 0, 44, 0, Math.PI * 2);
  c.arc(0, 0, 26, 0, Math.PI * 2, true);
  c.fill('evenodd');
  noShadow();
  c.strokeStyle = 'rgba(150,130,90,0.35)';
  for (let rad = 28; rad < 44; rad += 3) {
    c.lineWidth = 0.7;
    c.beginPath();
    c.arc(0, 0, rad, 0, Math.PI * 2);
    c.stroke();
  }
  c.fillStyle = '#b08b62';
  c.beginPath();
  c.arc(0, 0, 26, 0, Math.PI * 2);
  c.arc(0, 0, 22, 0, Math.PI * 2, true);
  c.fill('evenodd');
  c.restore();
  // paper offcuts
  const scrap = (x: number, y: number, col: string, pts: number[]) => {
    shadow(6);
    c.fillStyle = col;
    c.beginPath();
    c.moveTo(x + pts[0], y + pts[1]);
    for (let i = 2; i < pts.length; i += 2) c.lineTo(x + pts[i], y + pts[i + 1]);
    c.closePath();
    c.fill();
    noShadow();
  };
  scrap(40, 520, '#f2e7c4', [0, 0, 46, -8, 38, 26, 4, 30]);
  scrap(70, 560, '#d9e6ef', [0, 0, 30, 6, 12, 34]);
  scrap(1230, 90, '#f4f3ee', [0, 0, 40, 10, 22, 40]);
  scrap(1210, 700, '#dcebd9', [0, 0, 50, -6, 44, 22, 6, 18]);
  void r;
}

const rgba = (rr: number, g: number, b: number, a: number) => `rgba(${rr},${g},${b},${a.toFixed(3)})`;

export const SPECS: Record<string, Spec> = {
  // Card stock fibres, laid over any paper colour. Kept faint for log contrast.
  paper: {
    w: 256,
    h: 256,
    draw(c, r, w, h) {
      fibres(c, r, w, h, 900, () => rgba(70, 55, 35, 0.025 + r() * 0.035), [3, 12], 0.5);
      fibres(c, r, w, h, 500, () => rgba(255, 255, 255, 0.1 + r() * 0.12), [3, 10], 0.6);
      speckle(c, r, w, h, 90, () => rgba(60, 45, 30, 0.05 + r() * 0.06), [0.3, 0.8]);
    },
  },
  kraft: {
    w: 256,
    h: 256,
    draw(c, r, w, h) {
      fibres(c, r, w, h, 1400, () => rgba(60, 38, 16, 0.06 + r() * 0.1), [4, 16], 0.6);
      fibres(c, r, w, h, 700, () => rgba(235, 205, 160, 0.08 + r() * 0.14), [3, 12], 0.6);
      speckle(c, r, w, h, 260, () => rgba(45, 28, 12, 0.1 + r() * 0.2), [0.3, 1.1]);
    },
  },
  felt: {
    w: 256,
    h: 256,
    draw(c, r, w, h) {
      fibres(c, r, w, h, 2600, () => rgba(10, 20, 32, 0.08 + r() * 0.12), [3, 9], 0.7);
      fibres(c, r, w, h, 1800, () => rgba(190, 210, 230, 0.05 + r() * 0.08), [2, 8], 0.6);
    },
  },
  // Walnut table top, out of focus. Not tiled: drawn as one wide plate.
  table: {
    w: 1280,
    h: 800,
    type: 'image/webp',
    blur: 9,
    draw(c, r, w, h) {
      c.fillStyle = '#4a3324';
      c.fillRect(0, 0, w, h);
      const plank = 210;
      for (let y0 = 0; y0 < h; y0 += plank) {
        const tone = 0.85 + r() * 0.3;
        c.fillStyle = rgba(Math.round(78 * tone), Math.round(53 * tone), Math.round(36 * tone), 1);
        c.fillRect(0, y0, w, plank);
        for (let i = 0; i < 70; i++) {
          const y = y0 + r() * plank;
          const amp = 2 + r() * 7;
          const freq = 0.002 + r() * 0.006;
          const phase = r() * 10;
          c.strokeStyle = r() < 0.5 ? rgba(40, 24, 14, 0.12 + r() * 0.2) : rgba(140, 100, 66, 0.06 + r() * 0.12);
          c.lineWidth = 0.6 + r() * 2.4;
          c.beginPath();
          for (let x = 0; x <= w; x += 16) {
            const yy = y + Math.sin(x * freq + phase) * amp + Math.sin(x * freq * 3.1) * amp * 0.25;
            if (x === 0) c.moveTo(x, yy);
            else c.lineTo(x, yy);
          }
          c.stroke();
        }
        c.fillStyle = 'rgba(20,10,5,0.55)';
        c.fillRect(0, y0, w, 2);
      }
      tableClutter(c, r);
    },
  },
  // Film grain over the whole frame.
  grain: {
    w: 192,
    h: 192,
    draw(c, r, w, h) {
      const img = c.createImageData(w, h);
      for (let i = 0; i < img.data.length; i += 4) {
        const v = r() < 0.5 ? 0 : 255;
        img.data[i] = img.data[i + 1] = img.data[i + 2] = v;
        img.data[i + 3] = Math.floor(r() * r() * 34);
      }
      c.putImageData(img, 0, 0);
    },
  },
  vignette: {
    w: 512,
    h: 320,
    draw(c, _r, w, h) {
      c.save();
      c.scale(1, h / w);
      const g = c.createRadialGradient(w / 2, w / 2, w * 0.28, w / 2, w / 2, w * 0.78);
      g.addColorStop(0, 'rgba(12,8,4,0)');
      g.addColorStop(0.7, 'rgba(12,8,4,0.22)');
      g.addColorStop(1, 'rgba(12,8,4,0.6)');
      c.fillStyle = g;
      c.fillRect(0, 0, w, w);
      c.restore();
    },
  },
  // Fluorescent pink highlighter stroke with streaks and ragged ends.
  highlighter: {
    w: 640,
    h: 40,
    draw(c, r, w, h) {
      c.fillStyle = 'rgba(255,96,178,0.42)';
      c.beginPath();
      c.moveTo(4 + r() * 6, 5 + r() * 4);
      for (let x = 20; x < w - 10; x += 20) c.lineTo(x, 3 + r() * 4);
      c.lineTo(w - 2 - r() * 6, 6 + r() * 5);
      c.lineTo(w - 4 - r() * 8, h - 6 - r() * 5);
      for (let x = w - 20; x > 10; x -= 20) c.lineTo(x, h - 3 - r() * 4);
      c.lineTo(2 + r() * 8, h - 6 - r() * 4);
      c.closePath();
      c.fill();
      for (let i = 0; i < 14; i++) {
        c.fillStyle = r() < 0.5 ? 'rgba(255,255,255,0.10)' : 'rgba(255,60,160,0.12)';
        c.fillRect(0, 4 + r() * (h - 8), w, 1 + r() * 2);
      }
    },
  },
  // Masking tape: translucent, fibrous, with faint lengthwise streaks.
  tape: {
    w: 256,
    h: 64,
    draw(c, r, w, h) {
      c.fillStyle = 'rgba(234,222,186,0.9)';
      c.fillRect(0, 0, w, h);
      for (let i = 0; i < 18; i++) {
        c.fillStyle = r() < 0.5 ? 'rgba(255,255,255,0.12)' : 'rgba(150,130,90,0.08)';
        c.fillRect(0, r() * h, w, 1 + r() * 3);
      }
      fibres(c, r, w, h, 260, () => rgba(120, 100, 60, 0.05 + r() * 0.06), [3, 10], 0.5);
    },
  },
  // Corrugated card cross-section, repeated along a tray's cut edge.
  flute: {
    w: 18,
    h: 12,
    draw(c, _r, w, h) {
      c.fillStyle = '#a77c4f';
      c.fillRect(0, 0, w, h);
      c.fillStyle = '#8a6238';
      c.fillRect(0, 0, w, 1.5);
      c.fillRect(0, h - 1.5, w, 1.5);
      c.strokeStyle = '#6e4b29';
      c.lineWidth = 1.3;
      c.beginPath();
      for (let x = 0; x <= w; x += 1) {
        const y = h / 2 + Math.sin((x / w) * Math.PI * 2) * (h / 2 - 2);
        if (x === 0) c.moveTo(x, y);
        else c.lineTo(x, y);
      }
      c.stroke();
    },
  },
  // One running stitch of thick waxed thread, slightly slanted, with the
  // needle holes it goes in and out of. Repeated along the felt's edge.
  stitch: {
    w: 24,
    h: 10,
    draw(c) {
      stitch(c, false);
    },
  },
  stitchV: {
    w: 10,
    h: 24,
    draw(c) {
      stitch(c, true);
    },
  },
};

export const TEXTURES = Object.keys(SPECS);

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

let readable: boolean | undefined;

/**
 * Whether the page can read back what it draws on a canvas. Browsers that
 * resist fingerprinting (LibreWolf, Firefox with resistFingerprinting, Tor
 * Browser) hand back noise or a blank image instead, which would turn every
 * texture into a striped film over the page; there the page goes without.
 */
export function canvasReadable(doc: Document | undefined = globalThis.document): boolean {
  if (readable !== undefined) return readable;
  readable = false;
  try {
    const canvas = doc?.createElement('canvas');
    if (!canvas) return readable;
    canvas.width = 4;
    canvas.height = 2;
    const c = canvas.getContext('2d', { willReadFrequently: true });
    if (!c) return readable;
    const colours = ['#0bc81e', '#f0145a'];
    colours.forEach((col, i) => {
      c.fillStyle = col;
      c.fillRect(i * 2, 0, 2, 2);
    });
    const d = c.getImageData(0, 0, 4, 2).data;
    const want = colours.map((col) => [1, 3, 5].map((k) => parseInt(col.slice(k, k + 2), 16)));
    readable = Array.from({ length: 8 }, (_, px) => px).every((px) => {
      const [r, g, b] = want[px % 4 < 2 ? 0 : 1];
      const o = px * 4;
      return d[o] === r && d[o + 1] === g && d[o + 2] === b && d[o + 3] === 255;
    });
  } catch {
    readable = false;
  }
  return readable;
}

/** Forgets the readback check (tests). */
export function resetCanvasCheck(): void {
  readable = undefined;
}

/** Canvas renderer for the specs above; null where canvas is unavailable or unreadable. */
export const canvasRenderer: Renderer = async (name) => {
  const spec = SPECS[name];
  const doc = globalThis.document;
  if (!spec || !doc || !canvasReadable(doc)) return null;
  const canvas = doc.createElement('canvas');
  canvas.width = spec.w;
  canvas.height = spec.h;
  const c = canvas.getContext('2d');
  if (!c) return null;
  let seed = 7;
  for (const ch of name) seed = (seed * 31 + ch.charCodeAt(0)) >>> 0;
  spec.draw(c, rng(seed), spec.w, spec.h);
  let out = canvas;
  if (spec.blur) {
    const b = doc.createElement('canvas');
    b.width = spec.w;
    b.height = spec.h;
    const bc = b.getContext('2d');
    if (bc) {
      // Draw slightly enlarged so the blurred edge never shows transparent.
      bc.filter = `blur(${spec.blur}px)`;
      const m = spec.blur * 3;
      bc.drawImage(canvas, -m, -m, spec.w + 2 * m, spec.h + 2 * m);
      out = b;
    }
  }
  return new Promise<Blob | null>((resolve) => out.toBlob((blob) => resolve(blob), spec.type ?? 'image/png', 0.86));
};

export const textures = createTextureCache(canvasRenderer);

/** Paints every texture (once) and exposes them on the root element. */
export async function applyTextures(root: HTMLElement = document.documentElement): Promise<void> {
  if (root.dataset.textures === 'ready') return;
  await textures.apply(root, TEXTURES);
  root.dataset.textures = 'ready';
}
