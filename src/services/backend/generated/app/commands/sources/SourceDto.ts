// Generated from Rust. Run pnpm ipc:generate.
export type SourceDto = {
    id: string;
    display_name: string;
    identity: string;
    kind: string;
    provider: string;
    color: string | null;
    poll_minutes: number;
    notify: boolean;
    /**
     * Whether new items also land in the Inbox, not only in Feeds.
     */
    deliver_to_inbox: boolean;
    paused: boolean;
    /**
     * Whether the feed may be read from the local network.
     */
    allow_local_network: boolean;
    last_sync_at: string | null;
    /**
     * A message key (encoded with its parameters when it has any).
     */
    last_sync_error: string | null;
    last_sync_error_at: string | null;
    /**
     * Items still waiting in Inbox or To do with something unread.
     */
    unread_count: number;
    item_count: number;
};
