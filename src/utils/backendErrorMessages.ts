/**
 * Dedicated lazy i18n boundary for `backend.errors.*` messages.
 *
 * `scripts/i18n-split.mjs` assigns every backend error message (beyond the two
 * core fallbacks `unexpected` and `desktopUnavailable`) to this module's chunk,
 * so the main window never downloads ~460 error strings before the first frame.
 * Loaded on demand on the first backend failure or stored error render.
 */
export const BACKEND_ERROR_MESSAGES_LOADED = true;
