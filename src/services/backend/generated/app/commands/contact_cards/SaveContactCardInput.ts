// Generated from Rust. Run pnpm ipc:generate.
import type { CardFields } from "../../../core/contact_cards/CardFields";
export type SaveContactCardInput = {
    id?: string | null;
    /**
     * The account to create the card in; none keeps it on this device.
     */
    account_id?: string | null;
    fields: CardFields;
};
