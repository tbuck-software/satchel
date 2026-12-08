// Generated from Rust. Run pnpm ipc:generate.
import type { MailSecurity } from "../../../core/providers/security/MailSecurity";
/**
 * What an IMAP or POP3 account states about connection security. `null`
 * leaves the choice to the port.
 */
export type AccountConnectionSecurityDto = {
    incoming: MailSecurity | null;
    smtp: MailSecurity | null;
};
