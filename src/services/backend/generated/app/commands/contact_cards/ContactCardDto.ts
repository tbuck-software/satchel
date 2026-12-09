// Generated from Rust. Run pnpm ipc:generate.
import type { CardFields } from "../../../core/contact_cards/CardFields";
export type ContactCardDto = {
    id: string;
    account_id?: string | null;
    provider: string;
    fields: CardFields;
    /**
     * What an edit opened on: sent back with the save so a card that moved on
     * meanwhile becomes a conflict instead of being overwritten.
     */
    revision: number;
    /**
     * The server's version of the card; sent back with the save like `revision`.
     */
    etag?: string | null;
    /**
     * local | synced | pending | conflict | failed
     */
    sync_state: string;
    sync_error?: string | null;
    /**
     * The server's version while `sync_state` is `conflict`.
     */
    conflict?: CardFields | null;
    /**
     * changed | deleted while `sync_state` is `conflict`.
     */
    conflict_kind?: string | null;
    /**
     * A delete is waiting for, or contested by, the server.
     */
    deleting: boolean;
    created_at: string;
    updated_at: string;
};
