import type { InjectionKey, Ref } from 'vue';

/**
 * Where the phone's navigation bar takes the composer's sender and Send.
 *
 * The bar belongs to ComposerHost, the identity and the send state to
 * ComposeView inside it. The host provides the empty end of its bar, the view
 * teleports both there. Without a host (the standalone /compose route) nothing
 * is provided and both stay where the desktop has them, in the footer.
 */
export const COMPOSER_CHROME_SLOT: InjectionKey<Ref<HTMLElement | null>> = Symbol('composer-chrome-slot');
