// Generated from Rust. Run pnpm ipc:generate.
import type { WorkflowState } from "../../../core/workflow/states/WorkflowState";
import type { TransitionFailureCode } from "./TransitionFailureCode";
export type FailedTransitionDto = {
    thread_id: string;
    /**
     * Stable reason; the UI branches on this, never on `error`.
     */
    code: TransitionFailureCode;
    /**
     * Authoritative state, set with `StateChanged`.
     */
    found: WorkflowState | null;
    /**
     * Message key (a JSON `{key, params}` payload when it has params) for every code but `Other`, whose raw detail is for diagnostics.
     */
    error: string;
};
