// Generated from Rust. Run pnpm ipc:generate.
import type { ForeignRuleDto } from "./ForeignRuleDto";
export type ApiRulesAccountDto = {
    account_id: string;
    display_name: string;
    email: string;
    /**
     * `gmail` or `outlook`.
     */
    provider: string;
    enabled: boolean;
    /**
     * A change is queued or running.
     */
    syncing: boolean;
    synced_rule_count: number;
    last_sync_at: string | null;
    /**
     * A message key. `backend.errors.serverRules.scopeMissing` means the
     * account has to grant the permission again.
     */
    last_error: string | null;
    /**
     * Gmail: the verified forwarding addresses.
     */
    forward_addresses: Array<string>;
    foreign_rules: Array<ForeignRuleDto>;
};
