// Not part of the barrel: only the lazy calendar view needs it, and startup must not pay for it.
import { backendCommandsAvailable, invoke } from './core';

/** Titles of series changes that were undone in the background, once each. */
export async function backendTakeCalendarSplitNotices(): Promise<string[]> {
  return backendCommandsAvailable() ? invoke<string[]>('take_calendar_split_notices') : [];
}
