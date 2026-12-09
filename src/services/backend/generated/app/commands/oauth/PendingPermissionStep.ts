// Generated from Rust. Run pnpm ipc:generate.
/**
 * An optional consent of the setup wizard whose outcome it still has to show.
 * The outcome itself comes from polling `state`.
 */
export type PendingPermissionStep = {
    state: string;
    account_id: string;
    selected: Array<string>;
    offered: Array<string>;
};
