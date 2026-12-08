// Generated from Rust. Run pnpm ipc:generate.
export type TrustLocalCertificateInput = {
    /**
     * Omitted while the account is still being set up.
     */
    account_id?: string | null;
    host: string;
    port: number;
    /**
     * The login of the refused connection. An existing account's comes from
     * its own configuration instead.
     */
    login: string;
    /**
     * The fingerprint the person saw and confirmed.
     */
    fingerprint: string;
};
