/**
 * Copy to the clipboard, with a fallback for browsers or contexts without
 * the async clipboard (plain HTTP, denied permission): the text is selected
 * on the page instead so Ctrl+C works.
 */

/**
 * Copies `text`; true when it reached the clipboard. Otherwise selects the
 * contents of the element `fallbackId` and returns false.
 */
export async function copyText(text: string, fallbackId: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const el = document.getElementById(fallbackId);
    if (el) {
      const range = document.createRange();
      range.selectNodeContents(el);
      const sel = getSelection();
      sel?.removeAllRanges();
      sel?.addRange(range);
    }
    return false;
  }
}
