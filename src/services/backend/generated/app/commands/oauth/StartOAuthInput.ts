// Generated from Rust. Run pnpm ipc:generate.
export type StartOAuthInput = {
    account_id: string;
    provider: string;
    purpose?: string | null;
    /**
     * Several optional permissions in one consent; each may be declined.
     */
    purposes?: Array<string> | null;
    /**
     * Everything that was put to the user, ticked or not.
     */
    offered?: Array<string> | null;
    /**
     * The setup wizard asks, and wants the outcome back after a restart.
     */
    wizard_step?: boolean | null;
    /**
     * The setup wizard created this account for the sign-in.
     */
    created_account?: boolean | null;
};
