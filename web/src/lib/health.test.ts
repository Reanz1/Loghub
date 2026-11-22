import { describe, expect, it } from 'vitest';
import { gaugeValueText, gaugeWord, health, healthLabel, worst } from './health';

describe('health', () => {
  it('uses the 80 and 90 percent thresholds', () => {
    expect(health(null)).toBe('none');
    expect(health(Number.NaN)).toBe('none');
    expect(health(0)).toBe('ok');
    expect(health(79.9)).toBe('ok');
    expect(health(80)).toBe('high');
    expect(health(89.99)).toBe('high');
    expect(health(90)).toBe('critical');
    expect(health(100)).toBe('critical');
  });
  it('names high and critical in words', () => {
    expect(healthLabel('ok')).toBe('');
    expect(healthLabel('high')).toBe('high');
    expect(healthLabel('critical')).toBe('critical');
  });
  it('takes the worst band', () => {
    expect(worst('ok', 'critical', 'high')).toBe('critical');
    expect(worst()).toBe('none');
  });
});

describe('gauge text', () => {
  it('says stale instead of the health word, in text and for screen readers', () => {
    expect(gaugeWord('critical', false)).toBe('critical');
    expect(gaugeWord('ok', false)).toBe('');
    expect(gaugeWord('critical', true)).toBe('stale');
    expect(gaugeWord('none', true)).toBe('');
    expect(gaugeValueText('42%', 'ok', false)).toBe('42%');
    expect(gaugeValueText('95%', 'critical', false)).toBe('95%, critical');
    expect(gaugeValueText('42%', 'ok', true)).toBe('42%, stale');
    expect(gaugeValueText('–', 'none', true)).toBe('no figure');
  });
});
