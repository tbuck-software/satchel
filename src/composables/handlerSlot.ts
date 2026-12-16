/**
 * Decoupled single-handler slot so global shortcuts and navigation bars can
 * invoke an action on whichever mounted view currently owns it without pulling
 * that view into their import graph.
 */
export function createHandlerSlot() {
  let active: (() => void) | null = null;

  function invoke(): boolean {
    if (!active) return false;
    active();
    return true;
  }

  function register(handler: () => void): () => void {
    active = handler;
    return () => {
      if (active === handler) active = null;
    };
  }

  return { invoke, register };
}
