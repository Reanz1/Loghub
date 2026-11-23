/**
 * Papercraft: each guest's name is a postage stamp glued to its tray. The
 * picture says what kind of guest it is (a VM is a computer tower out in the
 * hills, a container guest is a stack of shipping containers on a dock, a
 * standalone host is a cabin); the printing (frame, sky, sun or moon) is
 * picked from the guest's id, so trays tell apart at a glance but every
 * stamp comes from the same set, in the desk's own colours.
 */
import { hash } from './pinned';
import type { Host } from './types';

export interface Palette {
  /** The coloured frame and the name band. */
  frame: string;
  sky: string;
  /** The sun, or the moon on a night sky. */
  light: string;
  hillBack: string;
  hillFront: string;
  /** Text printed on the sky (the node). */
  skyInk: string;
  night: boolean;
}

/** Felt blue, meadow green, brick red, night, ochre: the board's own inks. */
export const PALETTES: Palette[] = [
  { frame: '#2d4a62', sky: '#f0d9a8', light: '#d2503f', hillBack: '#a9b98f', hillFront: '#6f9a5f', skyInk: '#2d4a62', night: false },
  { frame: '#3f6b4a', sky: '#d3e3d8', light: '#e8b93a', hillBack: '#9fbf95', hillFront: '#5f8a5a', skyInk: '#24452e', night: false },
  { frame: '#a3231b', sky: '#f3e3bd', light: '#e8b93a', hillBack: '#c9a777', hillFront: '#8d6439', skyInk: '#7d1d14', night: false },
  { frame: '#22374a', sky: '#2d4a62', light: '#f4efe4', hillBack: '#4f6f7a', hillFront: '#36535f', skyInk: '#f4efe4', night: true },
  { frame: '#7a4f12', sky: '#f2e7c4', light: '#d2503f', hillBack: '#b5c48f', hillFront: '#7aa872', skyInk: '#5a3a0c', night: false },
];

export type Subject = 'tower' | 'containers' | 'cabin';

export interface StampLook {
  palette: Palette;
  subject: Subject;
  /** Tilt as glued, degrees: never quite straight. */
  tilt: number;
  /** Where the sun or moon stands, in the picture's 160-wide units. */
  lightX: number;
  /** Which way the hills roll (1 or -1). */
  flip: 1 | -1;
}

export const subjectOf = (kind: Host['kind']): Subject =>
  kind === 'qemu' ? 'tower' : kind === 'lxc' ? 'containers' : 'cabin';

export function stampLook(host: Pick<Host, 'id' | 'kind'>): StampLook {
  // A different stream from the notes' (lib/pinned.ts), so a note and its
  // stamp do not lean together.
  const [a, b, c, d] = hash(`stamp:${host.id}`, 4);
  const t = (a - 0.5) * 3.2;
  return {
    palette: PALETTES[Math.floor(b * PALETTES.length)],
    subject: subjectOf(host.kind),
    tilt: +(t + Math.sign(t || 1) * 0.6).toFixed(2),
    lightX: Math.round(40 + c * 64),
    flip: d < 0.5 ? 1 : -1,
  };
}
