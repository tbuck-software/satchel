// Generated from Rust. Run pnpm ipc:generate.
export type UpdateSourceInput = {
    id: string;
    name?: string | null;
    color?: string | null;
    poll_minutes?: number | null;
    notify?: boolean | null;
    deliver_to_inbox?: boolean | null;
    paused?: boolean | null;
    /**
     * Allows the feed to be read from the local network, or takes it back.
     */
    allow_local_network?: boolean | null;
    /**
     * With `true`: the origin the person confirmed. It has to be the origin
     * of the feed's address as stored now.
     */
    local_network_origin?: string | null;
};
