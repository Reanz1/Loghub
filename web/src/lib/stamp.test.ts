import { describe, expect, it } from 'vitest';
import { PALETTES, stampLook, subjectOf } from './stamp';
import { lookOf } from './pinned';

describe('stampLook', () => {
  it('pictures the kind of guest', () => {
    expect(subjectOf('qemu')).toBe('tower');
    expect(subjectOf('lxc')).toBe('containers');
    expect(subjectOf('standalone')).toBe('cabin');
    expect(stampLook({ id: 'x', kind: 'lxc' }).subject).toBe('containers');
  });
  it('is stable per guest, varied across guests, and never straight', () => {
    expect(stampLook({ id: 'pve1/101', kind: 'qemu' })).toEqual(stampLook({ id: 'pve1/101', kind: 'qemu' }));
    const used = new Set<string>();
    for (let i = 0; i < 200; i++) {
      const s = stampLook({ id: `guest-${i}`, kind: 'qemu' });
      used.add(s.palette.frame);
      expect(Math.abs(s.tilt)).toBeGreaterThanOrEqual(0.6);
      expect(Math.abs(s.tilt)).toBeLessThanOrEqual(2.2);
      expect(s.lightX).toBeGreaterThanOrEqual(40);
      expect(s.lightX).toBeLessThanOrEqual(104);
    }
    expect(used.size).toBe(PALETTES.length);
  });
  it('does not lean with the guest note', () => {
    const same = Array.from({ length: 50 }, (_, i) => `g${i}`).filter(
      (id) => Math.sign(stampLook({ id, kind: 'qemu' }).tilt) === Math.sign(lookOf(id).note),
    );
    expect(same.length).toBeGreaterThan(5);
    expect(same.length).toBeLessThan(45);
  });
});
