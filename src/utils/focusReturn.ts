/*
 * Focus goes back to what opened a surface. WebKit does not focus a clicked button, so
 * `document.activeElement` alone cannot name it; the click can, but only for its own turn.
 */

/** The trigger, then what to fall back to. Weak, so a removed row is not kept alive. */
export type Opener = readonly WeakRef<HTMLElement>[];

export interface Surface {
  root: () => Element | null | undefined;
  opener: Opener;
  /** Focus has been inside, so where it is now was chosen. */
  entered: boolean;
}

const TRIGGER = 'a[href], button, input, select, textarea, summary, [tabindex]';
const MAX_DEPTH = 6;
const surfaces = new Set<Surface>();
/** Roots of closed surfaces. A leave transition keeps one in the page, no place to focus. */
const closed = new WeakSet<Node>();
let acted: Opener = [];
let carried: Opener | null = null;

const resolve = (opener: Opener) => opener.flatMap((ref) => ref.deref() ?? []);
const weaken = (elements: HTMLElement[]) =>
  [...new Set(elements)].slice(0, MAX_DEPTH).map((element) => new WeakRef(element));

/** The element, then what stands in for it: its disclosure, the surface around it and that one's openers. */
function chainFrom(element: HTMLElement): HTMLElement[] {
  const summary = element.closest('details')?.querySelector<HTMLElement>(':scope > summary');
  let inner: Element | undefined;
  let owners: Opener = [];
  for (const { root, opener } of surfaces) {
    const candidate = root();
    if (candidate?.contains(element) && (!inner || inner.contains(candidate))) {
      inner = candidate;
      owners = opener;
    }
  }
  const around = inner ? [inner as HTMLElement, ...resolve(owners)] : [];
  return [element, ...(summary ? [summary] : []), ...around];
}

function forget() {
  acted = [];
  carried = null;
}

function note(event: Event) {
  const element = event.target instanceof Element ? event.target.closest<HTMLElement>(TRIGGER) : null;
  acted = element ? weaken(chainFrom(element)) : [];
  setTimeout(forget);
}

function enter(event: Event) {
  for (const surface of surfaces) {
    if (surface.root()?.contains(event.target as Node)) surface.entered = true;
  }
}

export function installFocusReturn(): () => void {
  const listeners = [['pointerdown', forget], ['keydown', forget], ['click', note], ['contextmenu', note], ['focusin', enter]] as const;
  for (const [type, listener] of listeners) document.addEventListener(type, listener, true);
  return () => {
    for (const [type, listener] of listeners) document.removeEventListener(type, listener, true);
    forget();
    surfaces.clear();
  };
}

/** What a surface opened now returns to. `from` names a trigger the click cannot, such as a hovered row. */
export function captureOpener(from?: HTMLElement | null): Opener {
  if (typeof document === 'undefined') return [];
  if (!from && carried) return carried;
  const focused = document.activeElement as HTMLElement | null;
  const lost = !focused || focused === document.body;
  const clicked = resolve(acted);
  // A click leaves focus on body or a focusable ancestor; focus elsewhere means something else asked.
  const trigger = from ?? (clicked[0] && (lost || focused.contains(clicked[0])) ? clicked[0] : null);
  const chain = !trigger ? [] : trigger === clicked[0] ? clicked : chainFrom(trigger);
  if (!lost) chain.push(...chainFrom(focused));
  return weaken(chain);
}

/** Name the opener of a surface opened later in this turn. */
export function carryOpener(opener: Opener) {
  carried = opener;
  setTimeout(forget);
}

/** Call before an await, and the result just before opening: the click is long over by then. */
export function holdOpener(): () => void {
  const opener = captureOpener();
  // Naming nobody must not hide a click that comes later.
  return () => void (opener.length && carryOpener(opener));
}

/** While a surface is up, what opens from inside it can fall back past it. */
export function registerSurface(root: Surface['root'], opener: Opener): Surface {
  const element = root();
  if (element) closed.delete(element);
  const surface = { root, opener, entered: false };
  surfaces.add(surface);
  return surface;
}

export function releaseSurface(surface: Surface) {
  surfaces.delete(surface);
}

/** The surface is going: nothing in it takes focus from here on. */
export function closeSurface(root: Surface['root']) {
  const element = root();
  if (element) closed.add(element);
}

function isClosed(element: Node | null): boolean {
  return Boolean(element) && (closed.has(element!) || isClosed(element!.parentNode));
}

/** A choice that navigates: no open surface goes back to what opened it, and focus follows the page. */
export function goToDestination() {
  for (const surface of surfaces) surface.opener = [];
  const main = document.querySelector<HTMLElement>('main');
  if (!main) return;
  // Only while it holds focus: a focusable `main` would take every click in WebKit.
  main.setAttribute('tabindex', '-1');
  main.addEventListener('blur', () => main.removeAttribute('tabindex'), { once: true });
  main.focus({ preventScroll: true });
}

/** A sheet's hand-back can miss on a busy page. Then `fallback` takes focus. */
export function settleFocus(fallback: () => HTMLElement | null | undefined) {
  requestAnimationFrame(() => requestAnimationFrame(() => {
    const active = document.activeElement;
    // A sheet entered since keeps it; only a leaving one is about to drop it.
    if (active && active !== document.body && !active.closest('.sheet-root[class*="-leave-"]')) return;
    fallback()?.focus({ preventScroll: true });
  }));
}

export function returnFocus({ root, opener, entered }: Surface) {
  const surface = root();
  const focused = document.activeElement;
  const candidates = resolve(opener);
  // Something that deliberately took focus keeps it. An ancestor of the trigger is only where
  // the click left it, unless focus has been into the surface since.
  const claimed = focused && focused !== document.body && !surface?.contains(focused);
  if (claimed && (entered || !(candidates[0] && focused.contains(candidates[0])))) return;
  for (const element of candidates) {
    const folded = element.closest('details:not([open])') && !element.closest('summary');
    if (!element.isConnected || surface?.contains(element) || folded || isClosed(element)) continue;
    element.focus({ preventScroll: true });
    if (document.activeElement === element) return;
  }
}
