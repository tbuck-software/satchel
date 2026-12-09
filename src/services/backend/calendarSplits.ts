// Not part of the barrel: only the lazy calendar view needs it, and startup must not pay for it.
import { backendCommandsAvailable, invoke } from './core';
import type { SeriesSplitStatus } from './generated/core/calendar/SeriesSplitStatus';

export type { SeriesSplitStatus };

/** Titles of series changes that were undone in the background, once each. */
export async function backendTakeCalendarSplitNotices(): Promise<string[]> {
  return backendCommandsAvailable() ? invoke<string[]>('take_calendar_split_notices') : [];
}

/** Unfinished series changes; dismissed records only on request. */
export async function backendListCalendarSeriesSplits(includeDismissed = true): Promise<SeriesSplitStatus[]> {
  return backendCommandsAvailable()
    ? invoke<SeriesSplitStatus[]>('list_calendar_series_splits', { includeDismissed })
    : [];
}

/** Stop retrying and release the series; the journal is kept. */
export async function backendStopCalendarSeriesSplit(id: string): Promise<void> {
  await invoke('stop_calendar_series_split', { id });
}

export async function backendDismissCalendarSeriesSplit(id: string): Promise<void> {
  await invoke('dismiss_calendar_series_split', { id });
}
