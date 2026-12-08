// Recurrence maths for the mock calendar: enough of RFC 5545 for the editor's rules.

export interface MockRecurrence {
  frequency: string;
  interval: number;
  weekdays: string[];
  until?: string | null;
  count?: number | null;
}

const DAY_MS = 86_400_000;
/** The backend expands a series for the next 455 days, at most 500 occurrences. */
const WINDOW_FUTURE_DAYS = 455;
const MAX_OCCURRENCES = 500;
const WEEKDAY_INDEX: Record<string, number> = { SU: 0, MO: 1, TU: 2, WE: 3, TH: 4, FR: 5, SA: 6 };
const INVALID = 'backend.errors.calendarRecurrenceInvalid';

export function parseBoundary(text: string, allDay: boolean): Date {
  return allDay ? new Date(`${text.slice(0, 10)}T00:00`) : new Date(text);
}

function pad(value: number): string {
  return String(value).padStart(2, '0');
}

export function formatBoundary(date: Date, allDay: boolean): string {
  if (allDay) return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  return date.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

/** Throws the backend's error key for a rule it would refuse. */
export function validateRecurrence(rule: MockRecurrence, first: Date): void {
  if (!['daily', 'weekly', 'monthly', 'yearly'].includes(rule.frequency)) throw new Error(INVALID);
  if (!Number.isInteger(rule.interval) || rule.interval < 1 || rule.interval > 99) throw new Error(INVALID);
  if (rule.until && rule.count) throw new Error(INVALID);
  if (rule.count != null && (!Number.isInteger(rule.count) || rule.count < 1 || rule.count > 999)) throw new Error(INVALID);
  if (rule.weekdays.some((day) => !(day in WEEKDAY_INDEX))) throw new Error(INVALID);
  if (rule.until) {
    const last = new Date(`${rule.until}T00:00`).getTime();
    if (!Number.isFinite(last) || last + DAY_MS <= first.getTime()) throw new Error(INVALID);
  }
}

function daysInMonth(year: number, month: number): number {
  return new Date(year, month + 1, 0).getDate();
}

/** Starts of a series, the first one included, keeping the wall-clock time. */
export function recurrenceStarts(first: Date, rule: MockRecurrence, now = Date.now()): Date[] {
  // Measured from the later of now and the start, so a far-off series still shows.
  const horizon = Math.max(now, first.getTime()) + WINDOW_FUTURE_DAYS * DAY_MS;
  const untilEnd = rule.until ? new Date(`${rule.until}T00:00`).getTime() + DAY_MS : Infinity;
  const limit = Math.min(rule.count ?? MAX_OCCURRENCES, MAX_OCCURRENCES);
  const out: Date[] = [];
  const take = (date: Date): boolean => {
    if (date.getTime() < first.getTime()) return true;
    if (date.getTime() >= untilEnd || date.getTime() > horizon || out.length >= limit) return false;
    out.push(date);
    return out.length < limit;
  };
  for (let step = 0; step < 20_000; step += rule.interval) {
    if (rule.frequency === 'daily') {
      const date = new Date(first);
      date.setDate(first.getDate() + step);
      if (!take(date)) break;
    } else if (rule.frequency === 'weekly') {
      const days = (rule.weekdays.length ? rule.weekdays : [Object.keys(WEEKDAY_INDEX)[first.getDay()]!])
        .map((code) => WEEKDAY_INDEX[code]!)
        .sort((a, b) => ((a + 6) % 7) - ((b + 6) % 7));
      const weekStart = new Date(first);
      weekStart.setDate(first.getDate() - ((first.getDay() + 6) % 7) + step * 7);
      let stop = false;
      for (const day of days) {
        const date = new Date(weekStart);
        date.setDate(weekStart.getDate() + ((day + 6) % 7));
        if (!take(date)) { stop = true; break; }
      }
      if (stop) break;
    } else {
      const month = rule.frequency === 'monthly' ? first.getMonth() + step : first.getMonth();
      const year = rule.frequency === 'yearly' ? first.getFullYear() + step : first.getFullYear();
      const date = new Date(first);
      date.setDate(1);
      date.setFullYear(year, month, 1);
      // A day the month lacks (the 31st, a leap day) skips that month.
      if (first.getDate() > daysInMonth(date.getFullYear(), date.getMonth())) continue;
      date.setDate(first.getDate());
      if (!take(date)) break;
    }
  }
  return out;
}
