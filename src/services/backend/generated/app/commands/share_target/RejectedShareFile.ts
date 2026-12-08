// Generated from Rust. Run pnpm ipc:generate.
/**
 * A file that was not attached. `reason` is `tooLarge`, `totalExceeded` or
 * `readFailed`; the frontend turns it into a message.
 */
export type RejectedShareFile = {
    name: string;
    reason: string;
    usedBytes: number;
};
