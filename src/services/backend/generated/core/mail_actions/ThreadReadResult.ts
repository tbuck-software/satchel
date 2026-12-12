// Generated from Rust. Run pnpm ipc:generate.
import type { ReadUndoReceipt } from "./ReadUndoReceipt";
export type ThreadReadResult = {
    thread_id: string;
    unread_count: number;
    undo: ReadUndoReceipt | null;
};
