/**
 * Format an extracted one-time passcode for visual scanning while keeping the
 * underlying paste value compact (no spaces or hyphens).
 */
export function formatOtpDisplay(code: string): string {
  if (/^\d+$/.test(code)) {
    if (code.length === 6) return `${code.slice(0, 3)} ${code.slice(3)}`;
    if (code.length === 8) return `${code.slice(0, 4)} ${code.slice(4)}`;
  }
  return code;
}
