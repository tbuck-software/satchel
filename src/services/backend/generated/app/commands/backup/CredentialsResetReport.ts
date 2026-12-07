// Generated from Rust. Run pnpm ipc:generate.
/**
 * Counts of what a reset cleared, for the confirmation toast.
 */
export type CredentialsResetReport = {
    accounts: number;
    pgp_keys: number;
    smime_keys: number;
    other_secrets: number;
};
