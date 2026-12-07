import { orderedLoad } from './internal/orderedLoad';
import { defineStore } from 'pinia';
import { ref } from 'vue';
import { hasOptionalGrant } from '@/utils/oauthGrants';
import {
  backendListInvites,
  backendListCalendarEvents,
  backendListCalendarSources,
  backendCreateCalendarEvent,
  backendDeleteCalendarEvent,
  backendRespondToCalendarEvent,
  backendOauthStatus,
  backendImportIcs,
  backendCommandsAvailable,
  backendRespondToInvite,
  backendSyncGoogleCalendar,
  backendSyncOutlookCalendar,
  backendSyncGroupware,
  type BackendCalendarEvent,
  type BackendCalendarInvite,
  type BackendCalendarSource,
  type RecurrenceScope,
} from '@/services/backend';

export const useInvitesStore = defineStore('invites', () => {
  const items = ref<BackendCalendarInvite[]>([]);
  const events = ref<BackendCalendarEvent[]>([]);
  const sources = ref<BackendCalendarSource[]>([]);
  const loader = orderedLoad();
  const { loading } = loader;
  const loaded = ref(false);
  const loadError = ref<{ cause: unknown } | null>(null);

  async function load() {
    // "Can I send commands?", not "am I in a Tauri webview?" — the second is
    // false under the mock transport, which left the calendar empty there and
    // every surface reading from it untestable (AGENTS.md, Frontend).
    if (!backendCommandsAvailable()) {
      loaded.value = true;
      return;
    }
    await loader.load(() => Promise.all([
      backendListInvites(), backendListCalendarEvents(), backendListCalendarSources(),
    ]), ([inviteRows, eventRows, sourceRows]) => {
      items.value = inviteRows;
      events.value = eventRows;
      sources.value = sourceRows;
      loaded.value = true;
      loadError.value = null;
    }, (error) => {
      // A missed local read does not invalidate the last complete snapshot.
      loadError.value = { cause: error };
    });
  }

  /**
   * Mirror the remote calendars (Google, Outlook and CalDAV) into the local events
   * table, then reload. Returns the collected error list so the caller can
   * surface it once — a missing scope should produce one toast, not a toast
   * per poll.
   *
   * The entries are backend errors, not text: summary entries are encoded
   * `{ key, params }` strings, a rejected command is whatever it rejected
   * with. Callers translate them (`backendErrorLabel`).
   */
  async function syncRemote(): Promise<unknown[]> {
    if (!backendCommandsAvailable()) return [];
    const [google, outlook, dav] = await Promise.allSettled([
      backendSyncGoogleCalendar(),
      backendSyncOutlookCalendar(),
      backendSyncGroupware(),
    ]);
    const errors: unknown[] = [];
    let checked = 0;
    for (const result of [google, outlook, dav]) {
      if (result.status === 'fulfilled') {
        checked += result.value.accounts_checked;
        errors.push(...result.value.errors);
      } else {
        errors.push(result.reason);
      }
    }
    if (checked > 0) await load();
    return errors;
  }

  async function createEvent(input: Parameters<typeof backendCreateCalendarEvent>[0]) {
    return loader.mutate(async () => {
      const event = await backendCreateCalendarEvent(input);
      const idx = events.value.findIndex((item) => item.id === event.id);
      if (idx >= 0) events.value.splice(idx, 1, event);
      else events.value.push(event);
      return event;
    }).then(async (event) => {
      // A series write moves rows beyond the returned one: reread the mirror.
      if (input.recurrence || (input.scope && input.scope !== 'this') || input.id?.includes('#occ:')) {
        await load();
      }
      return event;
    });
  }

  async function deleteEvent(id: string, scope?: RecurrenceScope) {
    await loader.mutate(async () => {
      await backendDeleteCalendarEvent(id, scope);
      events.value = events.value.filter((item) => item.id !== id);
    });
    if (scope && scope !== 'this') await load();
  }

  /** Whether a Google account has granted Satchel write access to its calendar. */
  async function calendarWriteGranted(accountId: string): Promise<boolean> {
    const status = await backendOauthStatus(accountId);
    return hasOptionalGrant('gmail', 'calendar_write', status.granted_scopes);
  }

  /** Answer an invitation that sits on a provider calendar. */
  async function respondToEvent(id: string, response: 'accepted' | 'declined' | 'tentative') {
    return loader.mutate(async () => {
      const event = await backendRespondToCalendarEvent(id, response);
      const idx = events.value.findIndex((item) => item.id === event.id);
      if (idx >= 0) events.value.splice(idx, 1, event);
      return event;
    });
  }

  /** Import a local calendar file and refresh the invite/event mirror. */
  async function importIcs(input: Parameters<typeof backendImportIcs>[0]) {
    const invite = await loader.mutate(() => backendImportIcs(input));
    await load();
    return invite;
  }

  function findByMessageId(messageId: string): BackendCalendarInvite | null {
    return items.value.find((inv) => inv.message_id === messageId) ?? null;
  }

  async function respond(
    inviteId: string,
    response: 'accepted' | 'declined' | 'tentative',
    comment?: string,
  ) {
    return loader.mutate(async () => {
      await backendRespondToInvite({ inviteId, response, comment });
      const idx = items.value.findIndex((inv) => inv.id === inviteId);
      const existing = idx >= 0 ? items.value[idx] : undefined;
      if (idx >= 0 && existing) {
        items.value[idx] = { ...existing, rsvp_status: response };
      }
    });
  }

  return {
    items,
    events,
    sources,
    loading,
    loaded,
    loadError,
    load,
    findByMessageId,
    respond,
    createEvent,
    deleteEvent,
    respondToEvent,
    calendarWriteGranted,
    importIcs,
    syncRemote,
  };
});
