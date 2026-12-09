// Generated from Rust. Run pnpm ipc:generate.
import type { CardFields } from "../../../core/contact_cards/CardFields";
export type SaveContactCardInput = {
    id?: string | null;
    /**
     * The account to create the card in; none keeps it on this device.
     */
    account_id?: string | null;
    fields: CardFields;
    /**
     * An edit: the groups of `fields` the user changed (`emails`, `notes`, ...).
     * The rest keep what the card holds now.
     */
    changed?: Array<string> | null;
    /**
     * An edit: the revision the editor opened on.
     */
    base_revision?: number | null;
    /**
     * An edit: the etag the editor opened on.
     */
    base_etag?: string | null;
};
