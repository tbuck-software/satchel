// Generated from Rust. Run pnpm ipc:generate.
import type { ApiRuleConflictDto } from "./ApiRuleConflictDto";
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
     * Turned off, but the provider has not confirmed that every copy is
     * gone.
     */
    cleanup_pending: boolean;
    /**
     * Gmail only: the person confirmed that Gmail matches `from` on its own
     * terms. Nothing is uploaded to the account before.
     */
    gmail_matching_acknowledged: boolean;
    /**
     * Copies that need the person: changed at the provider, or unclear.
     */
    conflicts: Array<ApiRuleConflictDto>;
    foreign_rules: Array<ForeignRuleDto>;
};
