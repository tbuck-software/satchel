// Generated from Rust. Run pnpm ipc:generate.
import type { ContactCardDto } from "./ContactCardDto";
import type { ContactDestinationDto } from "./ContactDestinationDto";
export type ContactCardDetailDto = {
    card: ContactCardDto;
    /**
     * The account behind the card and whether this device may write it, so a
     * profile opened cold can offer the consent action.
     */
    destination: ContactDestinationDto | null;
};
