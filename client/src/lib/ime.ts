/**
 * Whether a key press belongs to an input method (Japanese, Chinese, Korean): its Enter picks a
 * word and sends nothing. WebKit, the Linux app's engine, ends the word before it hands the page
 * that Enter, so `isComposing` is false by then and only the key code 229 tells.
 */
export function composing(e: Pick<KeyboardEvent, "isComposing" | "keyCode">): boolean {
  return e.isComposing || e.keyCode === 229;
}

/**
 * Whether a key press in a message box sends it: Enter, on a computer. A phone's keyboard has no
 * Shift+Enter for a second line, so there Enter is one, and the button beside the box sends.
 */
export function enterSends(
  e: Pick<KeyboardEvent, "key" | "shiftKey" | "isComposing" | "keyCode">,
  mobile: boolean,
): boolean {
  return e.key === "Enter" && !mobile && !e.shiftKey && !composing(e);
}
