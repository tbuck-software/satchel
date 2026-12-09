// Generated from Rust. Run pnpm ipc:generate.
/**
 * Narrows what a webhook receives. Empty lists match everything. A filter
 * with a field this version does not know is unreadable, not unrestricted:
 * `deny_unknown_fields` makes it fail closed.
 */
export type WebhookFilter = {
    account_ids: Array<string>;
    /**
     * Address or `@domain` fragments, matched case-insensitively against the
     * sender of a new message, or of any message in a changed thread.
     */
    senders: Array<string>;
    /**
     * Folder ids; a message or thread passes when it sits in one of them.
     */
    folders: Array<string>;
};
