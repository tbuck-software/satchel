// Generated from Rust. Run pnpm ipc:generate.
export type RuleFactDto = {
    /**
     * A stable name the UI translates (`from`, `subject`, `archive`, …).
     */
    kind: string;
    value: string | null;
    /**
     * Whether a Satchel rule can say the same.
     */
    mappable: boolean;
};
