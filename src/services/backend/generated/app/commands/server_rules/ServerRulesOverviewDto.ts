// Generated from Rust. Run pnpm ipc:generate.
import type { ApiRulesAccountDto } from "./ApiRulesAccountDto";
import type { RulePlacementDto } from "./RulePlacementDto";
import type { ServerRulesAccountDto } from "./ServerRulesAccountDto";
export type ServerRulesOverviewDto = {
    accounts: Array<ServerRulesAccountDto>;
    /**
     * Gmail and Outlook accounts, whose rules run on the provider (ADR 0026).
     */
    api_accounts: Array<ApiRulesAccountDto>;
    rules: Array<RulePlacementDto>;
};
