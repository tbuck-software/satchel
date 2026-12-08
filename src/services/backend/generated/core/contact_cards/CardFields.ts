// Generated from Rust. Run pnpm ipc:generate.
import type { CardAddress } from "./CardAddress";
import type { CardEmail } from "./CardEmail";
import type { CardPhone } from "./CardPhone";
/**
 * What a user edits and a provider stores.
 */
export type CardFields = {
    display_name?: string | null;
    given_name?: string | null;
    family_name?: string | null;
    organization?: string | null;
    job_title?: string | null;
    /**
     * `YYYY-MM-DD`, or `--MM-DD` when the year is unknown.
     */
    birthday?: string | null;
    notes?: string | null;
    emails: Array<CardEmail>;
    phones: Array<CardPhone>;
    addresses: Array<CardAddress>;
    categories: Array<string>;
    /**
     * Google contact groups the card is in, by resource name; sorted.
     */
    groups: Array<string>;
};
