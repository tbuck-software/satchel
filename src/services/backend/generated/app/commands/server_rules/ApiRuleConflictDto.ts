// Generated from Rust. Run pnpm ipc:generate.
export type ApiRuleConflictDto = {
    rule_id: string;
    /**
     * The local rule's name; `None` when it is gone.
     */
    rule_name: string | null;
    /**
     * `drifted`, `unresolved`, or `unresolvedForward` (it may forward, so
     * it cannot be retried).
     */
    kind: string;
};
