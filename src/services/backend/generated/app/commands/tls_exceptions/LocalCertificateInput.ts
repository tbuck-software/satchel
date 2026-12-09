// Generated from Rust. Run pnpm ipc:generate.
import type { MailProtocol } from "../../../core/providers/tls_trust/MailProtocol";
/**
 * One refused or pinned certificate: a stored account's server, or a server
 * met while an account is being set up.
 */
export type LocalCertificateInput = {
    account_id?: string | null;
    /**
     * Instead of `account_id` while the account does not exist yet.
     */
    setup_id?: string | null;
    protocol: MailProtocol;
    host: string;
    port: number;
    /**
     * The fingerprint the person saw and confirmed.
     */
    fingerprint: string;
    /**
     * The refusal that was shown. A confirmation spends it.
     */
    refusal_id: string;
};
