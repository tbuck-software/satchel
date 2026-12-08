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
     * The setup wizard created this account for the sign-in.
     */
    created_account?: boolean | null;
};
