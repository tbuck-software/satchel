import { createHandlerSlot } from './handlerSlot';

/**
 * Who answers `/` above a mail list. Its own module, like the Settings
 * filter's, so the global keyboard handler does not pull the list search into
 * its import graph.
 */
const slot = createHandlerSlot();

/** False when no list search field is on screen. */
export const focusListSearch = slot.invoke;
export const registerListSearchField = slot.register;
