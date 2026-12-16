import { createHandlerSlot } from './handlerSlot';

/**
 * Who answers `/` in Settings. Its own module so the global keyboard handler
 * does not pull the settings search into the startup bundle.
 */
const slot = createHandlerSlot();

/** False when no filter field is on screen. */
export const focusSettingsFilter = slot.invoke;
export const registerSettingsFilterField = slot.register;
