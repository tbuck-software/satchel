/*
 * WebKit does not focus a clicked button, so `document.activeElement` cannot say what opened a
 * dialog. This keeps what the user last acted on, followed by what opened its menu or dialog.
 */
const TRIGGER = 'a[href], button:not([disabled]), input:not([disabled]), select, textarea, summary, [contenteditable], [tabindex]';
const SURFACE = '[role="menu"], [role="dialog"], [role="alertdialog"]';
// Every engine focuses these on click; remembered here they would outlive an Escape that blurred them.
const TEXT_FIELD = 'textarea, [contenteditable]:not([contenteditable="false"]), input:not([type="checkbox"], [type="radio"], [type="button"], [type="submit"], [type="reset"])';
const MAX_DEPTH = 4;

let chain: HTMLElement[] = [];
let surface: Element | null = null;

function record(target: EventTarget | null, movesFocus: boolean) {
  if (!(target instanceof Element)) return;
  const element = target.closest<HTMLElement>(TRIGGER);
  const within = target.closest(SURFACE);
  if (!element || element.matches(TEXT_FIELD)) {
    // A click on the plain page takes focus away; one inside a menu or dialog keeps its openers.
    if (movesFocus && !within) chain = [];
    return;
  }
  const owners = !within ? [] : within === surface ? chain.slice(1) : chain;
  chain = [element, ...owners].slice(0, MAX_DEPTH);
  surface = within;
}

const onPointerDown = (event: Event) => record(event.target, true);
const onKeyDown = (event: KeyboardEvent) => {
  if (event.key === 'Enter' || event.key === ' ') record(event.target, false);
};

export function installOpenerTracking(): () => void {
  document.addEventListener('pointerdown', onPointerDown, true);
  document.addEventListener('keydown', onKeyDown, true);
  return () => {
    document.removeEventListener('pointerdown', onPointerDown, true);
    document.removeEventListener('keydown', onKeyDown, true);
    chain = [];
    surface = null;
  };
}

/** The element last acted on, then its owners. Entries may have left the document. */
export function activationChain(): readonly HTMLElement[] {
  return chain;
}
