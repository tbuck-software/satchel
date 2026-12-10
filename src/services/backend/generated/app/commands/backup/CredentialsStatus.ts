// Generated from Rust. Run pnpm ipc:generate.
export type CredentialsStatus = {
    total_accounts: number;
    encrypted_accounts: number;
    plaintext_accounts: number;
    master_key_present: boolean;
    /**
     * The key is gone, not merely unreachable: only a reset or a backup recovers.
     */
    master_key_lost: boolean;
    /**
     * The system would ask before the key can be read; explain, then unlock.
     */
    keychain_prompt_pending: boolean;
    /**
     * That question was denied or cancelled.
     */
    keychain_access_denied: boolean;
    database_bytes: number;
    /**
     * A restore is staged and takes effect on the next start.
     */
    restore_pending: boolean;
};
