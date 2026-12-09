// Generated from Rust. Run pnpm ipc:generate.
import type { MailProtocol } from "../../../core/providers/tls_trust/MailProtocol";
export type CertificatePinDto = {
    /**
     * `null` while the account is still being set up.
     */
    account_id: string | null;
    protocol: MailProtocol;
    host: string;
    port: number;
    fingerprint: string;
    /**
     * RFC 3339.
     */
    created_at: string;
};
