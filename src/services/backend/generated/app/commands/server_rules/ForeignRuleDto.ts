// Generated from Rust. Run pnpm ipc:generate.
import type { RuleFactDto } from "./RuleFactDto";
/**
 * A rule on the provider that Satchel did not create. Read-only.
 */
export type ForeignRuleDto = {
    remote_id: string;
    name: string | null;
    enabled: boolean;
    conditions: Array<RuleFactDto>;
    actions: Array<RuleFactDto>;
};
