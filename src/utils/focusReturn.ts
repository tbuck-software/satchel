/*
 * Focus goes back to what opened a surface. WebKit does not focus a clicked button, so
 * `document.activeElement` alone cannot name it; the click can, but only for its own turn.
 */

/** The trigger, then what to fall back to. Weak, so a removed row is not kept alive. */
export type Opener = readonly WeakRef<HTMLElement>[];

interface Surface {
  root: () => Element | null | undefined;
  opener: Opener;
}

const TRIGGER = 'a[href], button, input, select, textarea, summary, [tabindex]';
const MAX_DEPTH = 6;
const surfaces = new Set<Surface>();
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

export function installFocusReturn(): () => void {
  const listeners = [['pointerdown', forget], ['keydown', forget], ['click', note], ['contextmenu', note]] as const;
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
export function registerSurface(root: Surface['root'], opener: Opener): () => void {
  const surface = { root, opener };
  surfaces.add(surface);
  return () => void surfaces.delete(surface);
}

export function returnFocus(opener: Opener, surface?: Element | null) {
  const focused = document.activeElement;
  const candidates = resolve(opener);
  // Something that deliberately took focus keeps it. An ancestor of the trigger is only where
  // the click left it.
  const claimed = focused && focused !== document.body && !surface?.contains(focused);
  if (claimed && !(candidates[0] && focused.contains(candidates[0]))) return;
  for (const element of candidates) {
    const folded = element.closest('details:not([open])') && !element.closest('summary');
    if (!element.isConnected || surface?.contains(element) || folded) continue;
    element.focus({ preventScroll: true });
    if (document.activeElement === element) return;
  }
}
