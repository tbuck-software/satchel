import { createHandlerSlot } from './handlerSlot';

/**
 * Who answers "back to the top" for the mail list: tapping the Mail tab while
 * already on it, as on iOS. Its own module, like `listSearchFocus`, so the tab
 * bar does not pull the list into its import graph.
 */
const slot = createHandlerSlot();

/** False when no mail list is on screen. */
export const scrollListToTop = slot.invoke;
export const registerListScrollTop = slot.register;
