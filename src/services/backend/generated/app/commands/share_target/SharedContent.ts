// Generated from Rust. Run pnpm ipc:generate.
import type { OutgoingAttachmentInput } from "../messages/OutgoingAttachmentInput";
import type { RejectedShareFile } from "./RejectedShareFile";
export type SharedContent = {
    subject: string | null;
    text: string | null;
    to: Array<string>;
    cc: Array<string>;
    bcc: Array<string>;
    attachments: Array<OutgoingAttachmentInput>;
    rejected: Array<RejectedShareFile>;
};
