/** Stored reminder lead times in minutes; anything unusable counts as none. */
export function parseReminders(json: string | null | undefined): number[] {
  if (!json) return [];
  try {
    const parsed: unknown = JSON.parse(json);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((value): value is number => Number.isInteger(value) && value >= 0);
  } catch {
    return [];
  }
}
