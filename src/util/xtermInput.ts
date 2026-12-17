// WebKit can deliver IME text before its keydown. Letting that trailing 229
// reach xterm makes it ignore the next insertText until keyup (xterm.js #6144).
const TRAILING_KEY_MS = 50;

export function attachMacImeGuard(element: HTMLElement, isComposing: () => boolean): () => void {
  let pending: 'key' | 'text' | undefined;
  let expires = 0;
  const reset = () => { pending = undefined; };
  const mark = (kind: 'key' | 'text') => {
    pending = kind;
    expires = performance.now() + TRAILING_KEY_MS;
  };
  const recent = (kind: 'key' | 'text') => pending === kind && performance.now() < expires;
  const onKeyDown = (ev: KeyboardEvent) => {
    if (ev.key === 'Shift' || ev.key === 'CapsLock') {
      ev.stopPropagation();
      return;
    }
    if (ev.keyCode === 229 && recent('text')) {
      reset();
      ev.stopPropagation();
      return;
    }
    mark('key');
  };
  const onInput = (event: Event) => {
    const ev = event as InputEvent;
    if (!ev.data || ev.inputType !== 'insertText' || ev.isComposing || isComposing()) return;
    if (recent('key')) reset();
    else mark('text');
  };
  const onStart = () => { if (pending === 'text') reset(); };
  const onComposition = (ev: CompositionEvent) => {
    if (recent('key')) return;
    if (ev.data) mark('text');
    else reset();
  };

  const listeners = new AbortController();
  const options = { capture: true, signal: listeners.signal };
  element.addEventListener('keydown', onKeyDown, options);
  element.addEventListener('keyup', reset, options);
  element.addEventListener('input', onInput, options);
  element.addEventListener('compositionstart', onStart, options);
  element.addEventListener('compositionupdate', onComposition, options);
  element.addEventListener('compositionend', onComposition, options);
  element.addEventListener('blur', reset, options);
  return () => listeners.abort();
}
