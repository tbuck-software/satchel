/*
 * Where a mailto link in mail content goes. The composer store registers
 * itself, so a window without one (the .eml viewer) never loads it.
 */
type MailtoOpener = (recipients: string[], options: { subject?: string; body?: string }) => unknown;

let opener: MailtoOpener | null = null;

export function setMailtoOpener(next: MailtoOpener): void {
  opener = next;
}

export const openMailto: MailtoOpener = (recipients, options) => opener?.(recipients, options);
