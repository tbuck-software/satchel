// Generated from Rust. Run pnpm ipc:generate.
export type CertificatePinDto = {
    /**
     * `null` while the account is still being set up.
     */
    account_id: string | null;
    host: string;
    port: number;
    fingerprint: string;
    /**
     * RFC 3339.
     */
    created_at: string;
};
