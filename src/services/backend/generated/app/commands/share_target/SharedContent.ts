// Generated from Rust. Run pnpm ipc:generate.
import type { OutgoingAttachmentInput } from "../messages/OutgoingAttachmentInput";
import type { RejectedShareFile } from "./RejectedShareFile";
export type SharedContent = {
    /**
     * Names the share for `ack_pending_share`.
     */
    token: string;
    subject: string | null;
    text: string | null;
    to: Array<string>;
    cc: Array<string>;
    bcc: Array<string>;
    attachments: Array<OutgoingAttachmentInput>;
    rejected: Array<RejectedShareFile>;
    /**
     * Files past the per-share cap that were never looked at.
     */
    omittedFiles: number;
    /**
     * Queued shares evicted before this one arrived.
     */
    droppedShares: number;
    /**
     * Every share waiting, this one included: a new token means another arrived.
     * Android names only this one and announces new shares itself.
     */
    queued: Array<string>;
};
