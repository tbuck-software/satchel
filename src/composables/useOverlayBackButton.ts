import { onBeforeUnmount, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useUiStore } from '@/stores/ui';

/** Marks the history entries this composable owns, so it ignores real ones. */
const OVERLAY_STATE = 'satchel:overlay';

/** How many overlays an entry stands for: 0 for the router's own entries. */
function levelOf(state: unknown): number {
  const entry = state as { satchel?: unknown; satchelLevel?: unknown } | null | undefined;
  return entry?.satchel === OVERLAY_STATE ? Number(entry.satchelLevel) || 1 : 0;
}

/** Where an entry sits: the router's position, then the overlays stacked on it. */
function placeOf(state: unknown): { position: number; level: number } {
  const position = (state as { position?: unknown } | null | undefined)?.position;
  return { position: Number(position) || 0, level: levelOf(state) };
}

/**
 * Give the overlays history entries so the back gesture can step through them.
 *
 * Settings, its detail pane, account setup, the omni panel, the shortcut sheet
 * and the mobile screens inside a route are component state, not routes. Tauri's
 * Android activity decides what back does by asking `WebView.canGoBack()`, so
 * with no entry to return to it left the app — from a dialog the user only
 * wanted to dismiss.
 *
 * The current entry always stands for at least `ui.overlayDepth` levels,
 * mirrored again after every navigation because a route entry stands for none.
 * Leaving a level closes the topmost surface, and the store stays the single
 * place that decides what "topmost" means.
 *
 * Nothing native is involved, so a narrow browser window and a narrow app
 * window behave exactly like the phone.
 */
export function useOverlayBackButton() {
  const ui = useUiStore();
  if (typeof window === 'undefined') return;
  const router = useRouter();

  /** The entry on screen, kept so popstate knows what was left. */
  let here = placeOf(window.history.state);
  let timer: number | undefined;

  function cover() {
    while (here.level < ui.overlayDepth) {
      const level = here.level + 1;
      here = { ...here, level };
      // Vue Router stores its current/back/forward bookkeeping in
      // history.state. Dropping it here eventually makes a later
      // router.push() construct an invalid `undefined/` URL.
      window.history.pushState(
        { ...window.history.state, satchel: OVERLAY_STATE, satchelLevel: level },
        '',
      );
    }
  }

  /** After the current event: navigations and dismissals have settled by then. */
  function coverLater() {
    window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      here = placeOf(window.history.state);
      cover();
    }, 0);
  }

  const onPopState = (event: PopStateEvent) => {
    const left = here;
    here = placeOf(event.state);
    // Only going back closes anything; the depth alone does not tell the direction.
    const back = here.position < left.position
      || (here.position === left.position && here.level < left.level);
    // Forward, or between ordinary pages: the router's business.
    if (!back || here.level >= left.level) return;
    // A surface that stays open (an earlier palette step) needs its entry back.
    if (ui.dismissTopmostOverlay()) coverLater();
    // Whatever the entry stood for was already closed by hand: pass the press on.
    else window.history.back();
  };

  window.addEventListener('popstate', onPopState);
  const removeAfterEach = router.afterEach(coverLater);

  // Closing from the UI deliberately leaves the entry behind.
  //
  // Reclaiming it with history.go() looked tidier and was wrong: an overlay
  // often closes *because* it navigated — picking a result in the omni panel
  // closes the panel and pushes /search in the same tick — and the rewind then
  // undid the navigation the user had just asked for.
  const stop = watch(() => ui.overlayDepth, cover);

  onBeforeUnmount(() => {
    stop();
    removeAfterEach();
    window.clearTimeout(timer);
    window.removeEventListener('popstate', onPopState);
  });
}
