// Generated from Rust. Run pnpm ipc:generate.
import type { ActionPlacementDto } from "./ActionPlacementDto";
import type { LocalReasonDto } from "./LocalReasonDto";
import type { RuleConflictDto } from "./RuleConflictDto";
import type { RuleServerErrorDto } from "./RuleServerErrorDto";
export type RulePlacementDto = {
    rule_id: string;
    server_account_ids: Array<string>;
    local_reason: LocalReasonDto | null;
    /**
     * Compilable, but the server does not run this version yet.
     */
    pending: boolean;
    /**
     * Per action, in the rule's order. Empty when no account the rule
     * applies to has server rules on.
     */
    actions: Array<ActionPlacementDto>;
    /**
     * Provider refusals of this rule, per account.
     */
    errors: Array<RuleServerErrorDto>;
    /**
     * A copy at the provider needs the person (changed there, or unclear
     * which rule is Satchel's), per account.
     */
    conflicts: Array<RuleConflictDto>;
    /**
     * An enabled Gmail or Outlook account is in the rule's scope, so the
     * rule can be chosen to run on the server.
     */
    api_eligible: boolean;
    /**
     * Why the rule cannot run on the server of such an account.
     */
    api_unsupported: LocalReasonDto | null;
    /**
     * The provider matches the rule on its own terms (Gmail's sender), so
     * other mail can match than in Satchel: the person confirms that when
     * choosing it, and the rule says so afterwards.
     */
    api_inexact: boolean;
    /**
     * The address a rule at a provider may still forward to without being
     * Satchel's current copy, so Satchel does not forward there.
     */
    forward_held: string | null;
};
