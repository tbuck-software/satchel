// Generated from Rust. Run pnpm ipc:generate.
/**
 * Narrows what a webhook receives. Empty lists match everything.
 */
export type WebhookFilter = {
    account_ids: Array<string>;
    /**
     * Address or `@domain` fragments, matched case-insensitively against the
     * sender of a new message.
     */
    senders: Array<string>;
};
