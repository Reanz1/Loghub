import { afterEach, describe, expect, it, vi } from 'vitest';
import { copyText } from './clipboard';

describe('copyText', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    document.body.replaceChildren();
    getSelection()?.removeAllRanges();
  });

  it('writes to the clipboard when it can', async () => {
    const writeText = vi.fn(async () => {});
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    expect(await copyText('lht_x', 'nope')).toBe(true);
    expect(writeText).toHaveBeenCalledWith('lht_x');
  });

  it('selects the fallback element when the clipboard is missing or refuses', async () => {
    const el = document.createElement('code');
    el.id = 'secret';
    el.textContent = 'lht_y';
    document.body.append(el);
    vi.stubGlobal('navigator', {});
    expect(await copyText('lht_y', 'secret')).toBe(false);
    expect(getSelection()?.toString()).toBe('lht_y');
    getSelection()?.removeAllRanges();
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn(async () => Promise.reject(new Error('denied'))) } });
    expect(await copyText('lht_y', 'secret')).toBe(false);
    expect(getSelection()?.toString()).toBe('lht_y');
    // An unknown fallback id is not an error.
    expect(await copyText('lht_y', 'missing')).toBe(false);
  });
});
