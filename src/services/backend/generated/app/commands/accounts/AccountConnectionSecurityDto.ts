// Generated from Rust. Run pnpm ipc:generate.
import type { MailSecurity } from "../../../core/providers/security/MailSecurity";
import type { StoredPlaintext } from "../../../core/providers/security/StoredPlaintext";
/**
 * What an IMAP or POP3 account states about connection security. `null`
 * leaves the choice to the port.
 */
export type AccountConnectionSecurityDto = {
    incoming: MailSecurity | null;
    smtp: MailSecurity | null;
    /**
     * Set while the server is still stored with `tls: false`.
     */
    incoming_plaintext: StoredPlaintext | null;
    smtp_plaintext: StoredPlaintext | null;
};
