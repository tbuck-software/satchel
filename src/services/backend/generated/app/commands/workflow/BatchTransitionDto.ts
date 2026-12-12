// Generated from Rust. Run pnpm ipc:generate.
import type { ThreadReadResult } from "../../../core/mail_actions/ThreadReadResult";
import type { FailedTransitionDto } from "./FailedTransitionDto";
export type BatchTransitionDto = {
    applied: Array<string>;
    failed: Array<FailedTransitionDto>;
    read?: Array<ThreadReadResult>;
};
