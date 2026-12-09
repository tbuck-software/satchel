// Generated from Rust. Run pnpm ipc:generate.
/**
 * A flow a restarted app could still finish.
 */
export type OpenOAuthFlow = {
    state: string;
    account_id: string;
    provider: string;
    created_at: string;
    expires_at: string;
    created_account: boolean;
    /**
     * An optional consent, not a sign-in the wizard could resume.
     */
    permission_step: boolean;
};
