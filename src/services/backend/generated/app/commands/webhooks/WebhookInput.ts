// Generated from Rust. Run pnpm ipc:generate.
import type { WebhookFilter } from "../../../core/db/webhooks/WebhookFilter";
export type WebhookInput = {
    id?: string | null;
    /**
     * Without one the stored name stays.
     */
    name?: string | null;
    url: string;
    events: Array<string>;
    enabled: boolean;
    /**
     * Without one the stored secret stays.
     */
    secret?: string | null;
    clear_secret: boolean;
    /**
     * Without one the stored filter stays.
     */
    filter?: WebhookFilter | null;
    /**
     * Without one the stored choice stays (off for a new webhook).
     */
    include_preview?: boolean | null;
};
