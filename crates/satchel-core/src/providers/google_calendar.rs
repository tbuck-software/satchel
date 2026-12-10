//! Google Calendar over the Calendar API.
//!
//! Mirrors every calendar a Gmail account has visible in the Google Calendar
//! sidebar into `calendar_events` (`source = 'google'`). Recurring series
//! arrive expanded (`singleEvents=true`), one row per occurrence. The mirror
//! is rewritten per sync window; rows keep their `updated_at` while nothing
//! about them changed, so an editor's revision survives a sync.
//!
//! Writes (`write`) need the separate `calendar.events` grant. They go to
//! Google first and are mirrored from its answer.
//! CalDAV accounts (GroupWise & Co.) are mirrored separately by
//! `providers::dav::sync_groupware_account` into the same table.

use serde::Deserialize;
use sqlx::SqlitePool;

use crate::utils::oauth::{access_token_from_account_config, OAuthProvider};

pub mod write;

const API_BASE: &str = "https://www.googleapis.com/calendar/v3";

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_API_BASE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn api_base() -> String {
    #[cfg(test)]
    if let Some(base) = TEST_API_BASE.with(|base| base.borrow().clone()) {
        return base;
    }
    API_BASE.to_string()
}
/// How far back and forward the mirror reaches.
const WINDOW_PAST_DAYS: i64 = 90;
const WINDOW_FUTURE_DAYS: i64 = 365;

#[derive(Debug, Deserialize)]
struct CalendarListPage {
    #[serde(default)]
    items: Vec<CalendarListEntry>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CalendarListEntry {
    id: String,
    summary: Option<String>,
    #[serde(rename = "summaryOverride")]
    summary_override: Option<String>,
    #[serde(default)]
    primary: bool,
    /// Mirrors the visibility checkbox in the Google Calendar sidebar.
    #[serde(default)]
    selected: bool,
    /// `owner`, `writer`, `reader` or `freeBusyReader`.
    #[serde(rename = "accessRole")]
    access_role: Option<String>,
    /// What an event without reminders of its own follows.
    #[serde(rename = "defaultReminders", default)]
    default_reminders: Vec<GoogleReminder>,
    /// Where the calendar's all-day events begin at midnight.
    #[serde(rename = "timeZone")]
    time_zone: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleReminder {
    method: Option<String>,
    minutes: Option<i64>,
}

impl CalendarListEntry {
    fn zone(&self) -> Option<chrono_tz::Tz> {
        self.time_zone.as_deref().and_then(|zone| zone.parse().ok())
    }

    fn writable(&self) -> bool {
        matches!(self.access_role.as_deref(), Some("owner" | "writer"))
    }

    fn default_minutes(&self) -> Vec<i64> {
        self.default_reminders
            .iter()
            .filter(|reminder| reminder.method.as_deref() != Some("email"))
            .filter_map(|reminder| reminder.minutes)
            .collect()
    }
}

#[derive(Debug, Deserialize)]
struct EventsPage {
    #[serde(default)]
    items: Vec<GoogleEvent>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct GoogleEvent {
    id: String,
    #[serde(rename = "iCalUID")]
    ical_uid: Option<String>,
    status: Option<String>,
    summary: Option<String>,
    description: Option<String>,
    location: Option<String>,
    start: Option<GoogleEventTime>,
    end: Option<GoogleEventTime>,
    #[serde(default)]
    attendees: Vec<GoogleAttendee>,
    /// `transparent` leaves the time free; absent means `opaque`.
    transparency: Option<String>,
    etag: Option<String>,
    /// Set on one occurrence of a recurring series: the series' event id.
    #[serde(rename = "recurringEventId")]
    recurring_event_id: Option<String>,
    /// `default`, `birthday`, `outOfOffice`, `focusTime`, `workingLocation`, …
    #[serde(rename = "eventType")]
    event_type: Option<String>,
    #[serde(default)]
    locked: bool,
    #[serde(rename = "guestsCanModify", default)]
    guests_can_modify: bool,
    organizer: Option<GoogleOrganizer>,
    reminders: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct GoogleOrganizer {
    #[serde(rename = "self", default)]
    is_self: bool,
    email: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GoogleEventTime {
    /// All-day events carry `date` (YYYY-MM-DD), timed ones `dateTime`.
    date: Option<String>,
    #[serde(rename = "dateTime")]
    date_time: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GoogleAttendee {
    email: Option<String>,
    /// Marks the entry for the account whose calendar this is.
    #[serde(rename = "self", default)]
    is_self: bool,
    #[serde(rename = "responseStatus")]
    response_status: Option<String>,
}

/// The calendar grant of the stored Gmail row, without refreshing it. `None`
/// when the row is gone or says nothing; the refresh then decides.
async fn stored_calendar_grant(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Option<bool>, String> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT config FROM accounts WHERE id = ? AND provider = ?")
            .bind(account_id)
            .bind(OAuthProvider::Gmail.as_str())
            .fetch_optional(pool)
            .await
            .map_err(|err| crate::sync::errors::SyncError::Transient(err.to_string()).encoded())?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let config = crate::accounts::decrypt_account_config(account_id, &stored)
        .map_err(|err| crate::sync::errors::SyncError::credential_failure(err).encoded())?;
    Ok(crate::utils::oauth::google_calendar_read_granted(&config))
}

#[derive(Debug, Clone)]
pub(crate) struct MappedEvent {
    pub(crate) id: String,
    pub(crate) calendar_id: String,
    pub(crate) uid: String,
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) starts_at: String,
    pub(crate) ends_at: String,
    pub(crate) all_day: bool,
    pub(crate) attendees_json: String,
    pub(crate) transparent: bool,
    pub(crate) remote_href: String,
    pub(crate) etag: Option<String>,
    pub(crate) read_only: bool,
    pub(crate) recurrence_instance: bool,
    pub(crate) rich_description: bool,
    pub(crate) reminders_json: Option<String>,
    pub(crate) response_status: Option<String>,
}

/// Whether a description holds markup the plain-text editor would flatten.
fn is_rich_html(text: &str) -> bool {
    text.match_indices('<').any(|(at, _)| {
        let rest = &text[at + 1..];
        rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/') && rest.contains('>')
    })
}

/// What mapping an event needs to know about its calendar.
#[derive(Debug, Clone, Default)]
pub(crate) struct CalendarMeta {
    pub id: String,
    pub writable: bool,
    /// Reminders of the calendar, for events that follow them.
    pub default_reminders: Vec<i64>,
    /// The calendar's time zone; the viewer's when Google did not say.
    pub zone: Option<chrono_tz::Tz>,
    /// The account's own addresses (address and aliases). Google's `self` flag
    /// names the calendar's owner, who is somebody else on a delegated calendar.
    pub own: Vec<String>,
}

impl CalendarMeta {
    fn of(entry: &CalendarListEntry, own: &[String]) -> Self {
        Self {
            id: entry.id.clone(),
            writable: entry.writable(),
            default_reminders: entry.default_minutes(),
            zone: entry.zone(),
            own: own.to_vec(),
        }
    }

    /// Whether `email` is one of the account's own addresses.
    fn owns(&self, email: Option<&str>) -> bool {
        email.is_some_and(|email| {
            self.own
                .iter()
                .any(|own| own.eq_ignore_ascii_case(email.trim()))
        })
    }
}

/// Sync every visible Google calendar of one Gmail account. Returns the
/// number of events now mirrored locally.
pub async fn sync_account(pool: &SqlitePool, account_id: &str) -> Result<usize, String> {
    // An account that never granted calendar access is skipped before its
    // credentials are refreshed: offline or revoked, that failure is mail
    // sync's to report, not the calendar's.
    if stored_calendar_grant(pool, account_id).await? == Some(false) {
        return Ok(0);
    }
    let config = crate::utils::oauth::fresh_account_config_for_provider(
        pool,
        account_id,
        OAuthProvider::Gmail,
    )
    .await
    .map_err(|err| err.encoded())?;
    // The grant comes from the config the refresh returned: a reconnect after
    // the stored row was read may have added or withdrawn calendar access.
    if crate::utils::oauth::google_calendar_read_granted(&config) == Some(false) {
        return Ok(0);
    }
    let token = access_token_from_account_config(OAuthProvider::Gmail, &config)
        .await
        .map_err(|err| err.encoded())?;
    let client = crate::utils::http::client();

    let now = chrono::Utc::now();
    let time_min = (now - chrono::Duration::days(WINDOW_PAST_DAYS)).to_rfc3339();
    let time_max = (now + chrono::Duration::days(WINDOW_FUTURE_DAYS)).to_rfc3339();

    let calendars = select_calendars(fetch_calendar_list(&client, &token).await?);
    let own = crate::calendar::availability::account_addresses(pool, account_id)
        .await
        .map_err(|err| err.to_string())?;

    let mut events: Vec<MappedEvent> = Vec::new();
    for calendar in &calendars {
        let mut page_token: Option<String> = None;
        loop {
            let page = fetch_events_page(
                &client,
                &token,
                &calendar.id,
                &time_min,
                &time_max,
                page_token.as_deref(),
            )
            .await?;
            for item in page.items {
                if let Some(mapped) = map_event(account_id, &CalendarMeta::of(calendar, &own), item)
                {
                    events.push(mapped);
                }
            }
            match page.next_page_token {
                Some(next) if !next.is_empty() => page_token = Some(next),
                _ => break,
            }
        }
    }

    let events = dedupe_same_occurrence(events);
    replace_google_mirror(pool, account_id, &calendars, &events).await?;
    Ok(events.len())
}

/// Google's `freeBusy.query` caps the calendars of one request.
const FREE_BUSY_BATCH: usize = 50;

#[derive(Debug, Deserialize)]
struct FreeBusyResponse {
    #[serde(default)]
    calendars: std::collections::HashMap<String, FreeBusyCalendar>,
}

#[derive(Debug, Deserialize)]
struct FreeBusyCalendar {
    #[serde(default)]
    busy: Vec<FreeBusyPeriod>,
    /// `notFound`, `internalError`, … — Google will not say for this one.
    #[serde(default)]
    errors: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct FreeBusyPeriod {
    start: String,
    end: String,
}

/// Busy time of `addresses` as this Gmail account's Google Calendar sees it.
/// The `calendar.readonly` grant covers it; an account without the grant
/// answers for nobody. Addresses Google does not know or may not show are
/// left out, which makes them unknown.
pub async fn free_busy(
    pool: &SqlitePool,
    account_id: &str,
    addresses: &[String],
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
) -> Result<crate::calendar::free_busy::ProviderAnswers, String> {
    let mut answers = crate::calendar::free_busy::ProviderAnswers::default();
    if stored_calendar_grant(pool, account_id).await? == Some(false) {
        return Ok(answers);
    }
    let config = crate::utils::oauth::fresh_account_config_for_provider(
        pool,
        account_id,
        OAuthProvider::Gmail,
    )
    .await
    .map_err(|err| err.encoded())?;
    if crate::utils::oauth::google_calendar_read_granted(&config) == Some(false) {
        return Ok(answers);
    }
    let token = access_token_from_account_config(OAuthProvider::Gmail, &config)
        .await
        .map_err(|err| err.encoded())?;
    let client = crate::utils::http::client();
    // One chunk failing keeps what the others answered.
    for chunk in addresses.chunks(FREE_BUSY_BATCH) {
        let body = serde_json::json!({
            "timeMin": start.to_rfc3339(),
            "timeMax": end.to_rfc3339(),
            "items": chunk.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>(),
        });
        let response = match client
            .post(format!("{}/freeBusy", api_base()))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(account_id, %error, "google free/busy request failed");
                answers.failed.extend_from_slice(chunk);
                continue;
            }
        };
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let permanent = permanent_refusal(&body);
            tracing::warn!(
                account_id,
                status = status.as_u16(),
                permanent,
                "google free/busy refused"
            );
            if crate::calendar::free_busy::is_refusal(status.as_u16(), permanent) {
                answers.refused.extend_from_slice(chunk);
            } else {
                answers.failed.extend_from_slice(chunk);
            }
            continue;
        }
        match response.json::<FreeBusyResponse>().await {
            Ok(parsed) => answers.known.extend(map_free_busy(parsed, chunk)),
            Err(error) => {
                tracing::warn!(account_id, %error, "google free/busy response unreadable");
                answers.failed.extend_from_slice(chunk);
            }
        }
    }
    Ok(answers)
}

/// Whether a Google error body names only lasting reasons (`forbidden`,
/// `notFound`, `accessNotConfigured`, …). Rate, concurrency and quota reasons pass within
/// minutes, and a body without reasons proves nothing either way.
fn permanent_refusal(body: &str) -> bool {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let reasons = parsed["error"]["errors"]
        .as_array()
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error["reason"].as_str())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    !reasons.is_empty()
        && reasons.iter().all(|reason| {
            let reason = reason.to_ascii_lowercase();
            // rateLimitExceeded, userRateLimitExceeded, concurrentLimitExceeded,
            // quotaExceeded, …: all pass within minutes.
            !reason.contains("limit") && !reason.contains("quota")
        })
}

/// The answered addresses of one `freeBusy` response. Google keys calendars
/// by the id it was asked for, though not always in the same case.
fn map_free_busy(
    response: FreeBusyResponse,
    asked: &[String],
) -> std::collections::HashMap<String, Vec<crate::calendar::availability::Busy>> {
    let parse = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|time| time.with_timezone(&chrono::Utc))
    };
    let mut known = std::collections::HashMap::new();
    for (id, calendar) in response.calendars {
        let Some(address) = asked
            .iter()
            .find(|address| address.eq_ignore_ascii_case(&id))
        else {
            continue;
        };
        if !calendar.errors.is_empty() {
            continue;
        }
        let busy = calendar
            .busy
            .iter()
            .filter_map(|period| {
                Some(crate::calendar::availability::Busy {
                    start: parse(&period.start)?,
                    end: parse(&period.end)?,
                    tentative: false,
                })
            })
            .collect();
        known.insert(address.clone(), busy);
    }
    known
}

/// The calendars worth mirroring: whatever is ticked visible in the Google
/// Calendar sidebar, with the primary calendar first (it wins UID dedupe) and
/// as fallback when nothing is selected at all.
fn select_calendars(entries: Vec<CalendarListEntry>) -> Vec<CalendarListEntry> {
    let mut picked: Vec<CalendarListEntry> = entries
        .into_iter()
        .filter(|entry| entry.selected || entry.primary)
        .collect();
    picked.sort_by_key(|entry| !entry.primary);
    if picked.is_empty() {
        picked.push(CalendarListEntry {
            id: "primary".to_string(),
            summary: Some("Hauptkalender".to_string()),
            summary_override: None,
            primary: true,
            selected: true,
            access_role: None,
            default_reminders: Vec::new(),
            time_zone: None,
        });
    }
    picked
}

/// The same occurrence can appear in several calendars when an invite lands
/// both in the personal and a shared calendar. Recurring instances share one
/// iCalUID, so their start time is part of the key and must not be discarded.
fn dedupe_same_occurrence(events: Vec<MappedEvent>) -> Vec<MappedEvent> {
    let mut seen = std::collections::HashSet::new();
    events
        .into_iter()
        .filter(|event| seen.insert((event.uid.clone(), event.starts_at.clone())))
        .collect()
}

async fn fetch_calendar_list(
    client: &reqwest::Client,
    token: &str,
) -> Result<Vec<CalendarListEntry>, String> {
    let mut entries = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut url = reqwest::Url::parse(&format!("{}/users/me/calendarList", api_base()))
            .map_err(|err| err.to_string())?;
        if let Some(page_token) = page_token.as_deref() {
            url.query_pairs_mut().append_pair("pageToken", page_token);
        }
        let page: CalendarListPage = get_json(client, token, url).await?;
        entries.extend(page.items);
        match page.next_page_token {
            Some(next) if !next.is_empty() => page_token = Some(next),
            _ => break,
        }
    }
    Ok(entries)
}

async fn fetch_events_page(
    client: &reqwest::Client,
    token: &str,
    calendar_id: &str,
    time_min: &str,
    time_max: &str,
    page_token: Option<&str>,
) -> Result<EventsPage, String> {
    let mut url = reqwest::Url::parse(&format!("{}/calendars/x/events", api_base()))
        .map_err(|err| err.to_string())?;
    // Calendar ids contain `@` and `#`; path_segments_mut percent-encodes them.
    url.path_segments_mut()
        .map_err(|_| "invalid calendar URL".to_string())?
        .pop()
        .pop()
        .push(calendar_id)
        .push("events");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("singleEvents", "true");
        query.append_pair("maxResults", "250");
        query.append_pair("timeMin", time_min);
        query.append_pair("timeMax", time_max);
        if let Some(page_token) = page_token {
            query.append_pair("pageToken", page_token);
        }
    }
    get_json(client, token, url).await
}

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    token: &str,
    url: reqwest::Url,
) -> Result<T, String> {
    let response = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|err| format!("google calendar request failed: {err}"))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(explain_api_error(status, &body));
    }
    response
        .json()
        .await
        .map_err(|err| format!("google calendar response parse failed: {err}"))
}

/// These errors surface in the UI, so they explain the fix, not just the code.
fn explain_api_error(status: reqwest::StatusCode, body: &str) -> String {
    if status.as_u16() == 403 && body.contains("accessNotConfigured") {
        let base =
            "Die Google Calendar API ist im Google-Cloud-Projekt dieser App nicht aktiviert.";
        // Google's error body carries the project-specific activation link;
        // pass it through so nobody has to dig the project number out of the
        // client id.
        return match extract_console_url(body) {
            Some(url) => format!("{base} Aktivieren unter: {url}"),
            None => base.to_string(),
        };
    }
    if status.as_u16() == 403 || status.as_u16() == 401 {
        return "Der Kalender-Zugriff fehlt. Bitte das Google-Konto in den Einstellungen neu verbinden."
            .to_string();
    }
    format!("google calendar sync failed with status {status}: {body}")
}

fn extract_console_url(body: &str) -> Option<&str> {
    let start = body.find("https://console.developers.google.com")?;
    let rest = &body[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\\')
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// All-day reminders between Google's count (elapsed minutes before midnight
/// in the calendar's zone) and the editor's (the viewer's wall clock).
pub(crate) fn all_day_leads(
    leads: &[i64],
    date: &str,
    calendar_zone: Option<chrono_tz::Tz>,
    to_google: bool,
) -> Vec<i64> {
    use crate::calendar::reminders;
    // A mirrored all-day start reads `2026-12-09T00:00:00Z`.
    let Some(date) = date
        .get(..10)
        .and_then(|day| day.parse::<chrono::NaiveDate>().ok())
    else {
        return leads.to_vec();
    };
    let start = match calendar_zone {
        Some(zone) => reminders::midnight(date, &zone),
        None => reminders::midnight(date, &reminders::Wall),
    };
    let Some(start) = start else {
        return leads.to_vec();
    };
    let mut converted: Vec<i64> = leads
        .iter()
        .map(|lead| {
            if to_google {
                reminders::all_day_to_provider(date, *lead, start, &reminders::Wall)
            } else {
                reminders::all_day_from_provider(date, *lead, start, &reminders::Wall)
            }
        })
        .collect();
    converted.sort_unstable();
    converted.dedup();
    converted
}

/// An event for the mirror; `None` for a cancelled one or one without a start.
pub(crate) fn map_event(
    account_id: &str,
    calendar: &CalendarMeta,
    event: GoogleEvent,
) -> Option<MappedEvent> {
    if event.status.as_deref() == Some("cancelled") {
        return None;
    }
    let start = event.start.as_ref()?;
    let end = event.end.as_ref();
    let all_day = start.date.is_some();
    let starts_at = normalize_time(start)?;
    let ends_at = end
        .and_then(normalize_time)
        .unwrap_or_else(|| starts_at.clone());
    // A meeting the account declined stays on its calendar but takes no time.
    let is_own = |attendee: &GoogleAttendee| {
        if calendar.own.is_empty() {
            attendee.is_self
        } else {
            calendar.owns(attendee.email.as_deref())
        }
    };
    let declined = event.attendees.iter().any(|attendee| {
        is_own(attendee) && attendee.response_status.as_deref() == Some("declined")
    });
    let transparent = declined || event.transparency.as_deref() == Some("transparent");
    // Only the organizer changes an event, unless guests may; birthdays and
    // the like are Google's own. Answering stays possible.
    let editable = calendar.writable
        && !event.locked
        && event
            .event_type
            .as_deref()
            .is_none_or(|kind| kind == "default")
        && (event
            .organizer
            .as_ref()
            .is_none_or(|organizer| organizer.is_self)
            || event.guests_can_modify);
    let own_answer = event
        .attendees
        .iter()
        .find(|attendee| is_own(attendee))
        .and_then(|attendee| attendee.response_status.clone());
    let organizes = event.organizer.as_ref().is_some_and(|organizer| {
        if calendar.own.is_empty() {
            organizer.is_self
        } else {
            calendar.owns(organizer.email.as_deref())
        }
    });
    let mut reminders = crate::calendar::reminders::from_google(
        event.reminders.as_ref(),
        &calendar.default_reminders,
    );
    if all_day {
        reminders = all_day_leads(&reminders, &starts_at, calendar.zone, false);
    }
    let calendar_id = calendar.id.as_str();

    Some(MappedEvent {
        // Event ids are only unique per calendar, so the calendar is part of
        // the row id.
        id: format!("gcal-{account_id}-{calendar_id}-{}", event.id),
        remote_href: format!("{}/{calendar_id}", event.id),
        etag: event.etag.clone(),
        read_only: !editable,
        recurrence_instance: event.recurring_event_id.is_some(),
        rich_description: event.description.as_deref().is_some_and(is_rich_html),
        reminders_json: Some(crate::calendar::reminders::to_json(&reminders)),
        response_status: own_answer.filter(|_| !organizes),
        calendar_id: calendar_id.to_string(),
        uid: event.ical_uid.unwrap_or(event.id),
        title: event
            .summary
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            // An empty title is the frontend's to name in the viewer's language.
            .unwrap_or_default(),
        description: event.description.filter(|value| !value.trim().is_empty()),
        location: event.location.filter(|value| !value.trim().is_empty()),
        starts_at,
        ends_at,
        all_day,
        attendees_json: serde_json::to_string(
            &event
                .attendees
                .into_iter()
                .filter_map(|attendee| attendee.email)
                .collect::<Vec<_>>(),
        )
        .unwrap_or_else(|_| "[]".to_string()),
        transparent,
    })
}

/// RFC3339 UTC, matching what the ICS pipeline stores.
fn normalize_time(time: &GoogleEventTime) -> Option<String> {
    if let Some(date_time) = time.date_time.as_deref() {
        let parsed = chrono::DateTime::parse_from_rfc3339(date_time).ok()?;
        return Some(
            parsed
                .with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        );
    }
    // All-day boundaries are plain calendar dates; store them as UTC midnight
    // the same way VALUE=DATE from ICS attachments is stored.
    let date = time.date.as_deref()?;
    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(format!("{}T00:00:00Z", parsed.format("%Y-%m-%d")))
}

/// The mirror is authoritative for `source='google'`: replace the account's
/// rows in one transaction so deletions on the Google side disappear locally.
fn calendar_name(calendar: &CalendarListEntry) -> &str {
    calendar
        .summary_override
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            calendar
                .summary
                .as_deref()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or(&calendar.id)
}

async fn replace_google_mirror(
    pool: &SqlitePool,
    account_id: &str,
    calendars: &[CalendarListEntry],
    events: &[MappedEvent],
) -> Result<(), String> {
    use crate::db::calendar::{GoogleCalendarEvent, GoogleCalendarSource};
    let sources = calendars
        .iter()
        .map(|calendar| GoogleCalendarSource {
            remote_id: &calendar.id,
            name: calendar_name(calendar),
        })
        .collect::<Vec<_>>();
    let events = events
        .iter()
        .map(|event| GoogleCalendarEvent {
            id: &event.id,
            uid: &event.uid,
            title: &event.title,
            description: event.description.as_deref(),
            location: event.location.as_deref(),
            starts_at: &event.starts_at,
            ends_at: &event.ends_at,
            all_day: event.all_day,
            attendees_json: &event.attendees_json,
            calendar_id: &event.calendar_id,
            transparent: event.transparent,
            remote_href: &event.remote_href,
            etag: event.etag.as_deref(),
            read_only: event.read_only,
            recurrence_instance: event.recurrence_instance,
            rich_description: event.rich_description,
            reminders_json: event.reminders_json.as_deref(),
            response_status: event.response_status.as_deref(),
        })
        .collect::<Vec<_>>();
    crate::db::calendar::CalendarRepository::new(pool)
        .replace_google_mirror(account_id, &sources, &events)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command lists accounts before this call refreshes credentials. A
    /// reconnect in between decides the grant, not the listing's snapshot.
    #[tokio::test]
    async fn the_calendar_grant_comes_from_the_refreshed_config() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        let mail_only = serde_json::json!({"oauth": {
            "provider": "gmail", "client_id": "fixture-client",
            "access_token": "mail-access", "refresh_token": "mail-refresh",
            "scope": crate::utils::oauth::GOOGLE_MAIL_SCOPE,
            "expires_at": "2099-01-01T00:00:00Z"
        }})
        .to_string();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
            VALUES ('account', 'Fixture', 'fixture@example.test', 'gmail', ?, 'encrypted-in-config', '2026-01-01', '2026-01-01')")
            .bind(crate::accounts::encrypt_account_config("account", &mail_only).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        // Without the calendar grant no Calendar request is made at all.
        assert_eq!(sync_account(&pool, "account").await, Ok(0));
    }

    /// An account that never granted calendar access has no calendar to fail
    /// on: offline or revoked, its refresh failure belongs to mail sync.
    #[tokio::test]
    async fn a_mail_only_account_is_skipped_before_its_credentials_are_refreshed() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        // Expired, and no refresh token: any refresh attempt fails permanently.
        let mail_only = serde_json::json!({"oauth": {
            "provider": "gmail", "client_id": "fixture-client",
            "access_token": "mail-access",
            "scope": crate::utils::oauth::GOOGLE_MAIL_SCOPE,
            "expires_at": "2000-01-01T00:00:00Z"
        }})
        .to_string();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
            VALUES ('account', 'Fixture', 'fixture@example.test', 'gmail', ?, 'encrypted-in-config', '2026-01-01', '2026-01-01')")
            .bind(crate::accounts::encrypt_account_config("account", &mail_only).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(sync_account(&pool, "account").await, Ok(0));
        let error: Option<String> = sqlx::query_scalar("SELECT last_oauth_error FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(error, None, "the calendar never tried to refresh");
    }

    fn timed(date_time: &str) -> GoogleEventTime {
        GoogleEventTime {
            date: None,
            date_time: Some(date_time.to_string()),
        }
    }

    #[test]
    fn surfaces_the_activation_link_from_googles_error_body() {
        let body = r#"{"error":{"code":403,"message":"Google Calendar API has not been used in project 1050804431145 before or it is disabled. Enable it by visiting https://console.developers.google.com/apis/api/calendar-json.googleapis.com/overview?project=1050804431145 then retry.","status":"PERMISSION_DENIED","details":[{"reason":"accessNotConfigured"}]}}"#;
        let message = explain_api_error(reqwest::StatusCode::FORBIDDEN, body);
        assert!(
            message.contains(
                "https://console.developers.google.com/apis/api/calendar-json.googleapis.com/overview?project=1050804431145"
            ),
            "message should carry the activation link: {message}"
        );
    }

    #[test]
    fn converts_offset_times_to_utc() {
        assert_eq!(
            normalize_time(&timed("2026-07-14T16:00:00+02:00")).as_deref(),
            Some("2026-07-14T14:00:00Z")
        );
    }

    #[test]
    fn stores_all_day_dates_at_utc_midnight() {
        let time = GoogleEventTime {
            date: Some("2026-07-14".to_string()),
            date_time: None,
        };
        assert_eq!(
            normalize_time(&time).as_deref(),
            Some("2026-07-14T00:00:00Z")
        );
    }

    #[test]
    fn drops_cancelled_events_and_events_without_start() {
        let cancelled = GoogleEvent {
            id: "a".into(),
            ical_uid: None,
            status: Some("cancelled".into()),
            summary: Some("Weg".into()),
            description: None,
            location: None,
            start: Some(timed("2026-07-14T16:00:00Z")),
            end: None,
            attendees: vec![],
            transparency: None,
            ..Default::default()
        };
        assert!(map_event("acc", &meta("primary"), cancelled).is_none());

        let startless = GoogleEvent {
            id: "b".into(),
            ical_uid: None,
            status: None,
            summary: None,
            description: None,
            location: None,
            start: None,
            end: None,
            attendees: vec![],
            transparency: None,
            ..Default::default()
        };
        assert!(map_event("acc", &meta("primary"), startless).is_none());
    }

    #[test]
    fn maps_titles_uids_and_attendees() {
        let event = GoogleEvent {
            id: "evt-1".into(),
            ical_uid: Some("uid-1@google.com".into()),
            status: Some("confirmed".into()),
            summary: Some("  Planung  ".into()),
            description: Some("Agenda".into()),
            location: Some("Raum 1".into()),
            start: Some(timed("2026-07-14T16:00:00+02:00")),
            end: Some(timed("2026-07-14T17:00:00+02:00")),
            attendees: vec![
                GoogleAttendee {
                    email: Some("a@example.com".into()),
                    is_self: false,
                    response_status: None,
                },
                GoogleAttendee {
                    email: None,
                    is_self: false,
                    response_status: None,
                },
            ],
            transparency: None,
            ..Default::default()
        };
        let mapped =
            map_event("acc-1", &meta("team@group.calendar.google.com"), event).expect("maps");
        assert_eq!(mapped.id, "gcal-acc-1-team@group.calendar.google.com-evt-1");
        assert_eq!(mapped.calendar_id, "team@group.calendar.google.com");
        assert_eq!(mapped.uid, "uid-1@google.com");
        assert_eq!(mapped.title, "Planung");
        assert_eq!(mapped.starts_at, "2026-07-14T14:00:00Z");
        assert_eq!(mapped.ends_at, "2026-07-14T15:00:00Z");
        assert!(!mapped.all_day);
        assert_eq!(mapped.attendees_json, r#"["a@example.com"]"#);
        assert!(!mapped.transparent);
    }

    #[test]
    fn rate_and_quota_403s_are_not_lasting_refusals() {
        let body = |reason: &str| {
            format!(
                r#"{{"error":{{"code":403,"errors":[{{"domain":"usageLimits","reason":"{reason}"}}]}}}}"#
            )
        };
        assert!(!permanent_refusal(&body("rateLimitExceeded")));
        assert!(!permanent_refusal(&body("userRateLimitExceeded")));
        assert!(!permanent_refusal(&body("quotaExceeded")));
        assert!(!permanent_refusal(&body("concurrentLimitExceeded")));
        assert!(permanent_refusal(&body("forbidden")));
        assert!(permanent_refusal(&body("notFound")));
        // No reasons, or no JSON: nothing proves it lasts.
        assert!(!permanent_refusal(r#"{"error":{"code":403}}"#));
        assert!(!permanent_refusal("<html>Forbidden</html>"));
    }

    #[test]
    fn free_busy_answers_only_for_calendars_without_errors() {
        let response: FreeBusyResponse = serde_json::from_str(
            r#"{"kind":"calendar#freeBusy","calendars":{
                "Lena@Example.com":{"busy":[{"start":"2026-11-09T09:00:00Z","end":"2026-11-09T10:30:00+00:00"}]},
                "free@example.com":{"busy":[]},
                "stranger@elsewhere.test":{"errors":[{"domain":"global","reason":"notFound"}],"busy":[]},
                "not-asked@example.com":{"busy":[]}}}"#,
        )
        .unwrap();
        let asked = [
            "lena@example.com".to_string(),
            "free@example.com".to_string(),
            "stranger@elsewhere.test".to_string(),
        ];
        let known = map_free_busy(response, &asked);
        assert_eq!(known.len(), 2);
        let lena = &known["lena@example.com"];
        assert_eq!(lena.len(), 1);
        assert_eq!(lena[0].start.to_rfc3339(), "2026-11-09T09:00:00+00:00");
        assert_eq!(lena[0].end.to_rfc3339(), "2026-11-09T10:30:00+00:00");
        assert!(known["free@example.com"].is_empty());
        assert!(!known.contains_key("stranger@elsewhere.test"));
    }

    #[test]
    fn free_events_and_declined_meetings_leave_the_time_free() {
        let event: GoogleEvent = serde_json::from_str(
            r#"{"id":"a","start":{"dateTime":"2026-07-14T16:00:00Z"},"transparency":"transparent"}"#,
        )
        .unwrap();
        assert!(
            map_event("acc", &meta("primary"), event)
                .unwrap()
                .transparent
        );

        let declined: GoogleEvent = serde_json::from_str(
            r#"{"id":"b","start":{"dateTime":"2026-07-14T16:00:00Z"},
                "attendees":[{"email":"boss@example.com","responseStatus":"accepted"},
                             {"email":"me@example.com","self":true,"responseStatus":"declined"}]}"#,
        )
        .unwrap();
        assert!(
            map_event("acc", &meta("primary"), declined)
                .unwrap()
                .transparent
        );

        let accepted: GoogleEvent = serde_json::from_str(
            r#"{"id":"c","start":{"dateTime":"2026-07-14T16:00:00Z"},"transparency":"opaque",
                "attendees":[{"email":"me@example.com","self":true,"responseStatus":"accepted"}]}"#,
        )
        .unwrap();
        assert!(
            !map_event("acc", &meta("primary"), accepted)
                .unwrap()
                .transparent
        );
    }

    #[test]
    fn the_account_is_found_by_its_addresses_not_by_the_calendars_self_flag() {
        // A delegated calendar: `self` is its owner, who declined; the account
        // (an alias of it) is a guest of its own and accepted.
        let event = |attendees: &str| -> GoogleEvent {
            serde_json::from_str(&format!(
                r#"{{"id":"d","start":{{"dateTime":"2026-07-14T16:00:00Z"}},
                    "organizer":{{"email":"boss@example.com","self":true}},
                    "attendees":{attendees}}}"#
            ))
            .unwrap()
        };
        let mut delegate = meta("boss@example.com");
        delegate.own = vec!["me@example.com".into(), "me+work@example.com".into()];
        let owner_declined =
            event(r#"[{"email":"boss@example.com","self":true,"responseStatus":"declined"}]"#);
        let mapped = map_event("acc", &delegate, owner_declined).unwrap();
        // Not the account's answer: nothing to show, and its time stays busy.
        assert_eq!(mapped.response_status, None);
        assert!(!mapped.transparent);

        let alias_guest = event(
            r#"[{"email":"boss@example.com","self":true,"responseStatus":"declined"},
                {"email":"ME+work@example.com","responseStatus":"accepted"}]"#,
        );
        let mapped = map_event("acc", &delegate, alias_guest).unwrap();
        assert_eq!(mapped.response_status.as_deref(), Some("accepted"));
        assert!(!mapped.transparent);

        let alias_declined = event(r#"[{"email":"me@example.com","responseStatus":"declined"}]"#);
        let mapped = map_event("acc", &delegate, alias_declined).unwrap();
        assert_eq!(mapped.response_status.as_deref(), Some("declined"));
        assert!(mapped.transparent);
    }

    fn entry(id: &str, primary: bool, selected: bool) -> CalendarListEntry {
        CalendarListEntry {
            time_zone: None,
            id: id.into(),
            summary: None,
            summary_override: None,
            primary,
            selected,
            access_role: None,
            default_reminders: Vec::new(),
        }
    }

    fn meta(id: &str) -> CalendarMeta {
        CalendarMeta {
            zone: None,
            id: id.into(),
            writable: true,
            default_reminders: vec![10],
            own: Vec::new(),
        }
    }

    #[test]
    fn mirrors_the_sidebar_selection_with_primary_first() {
        let picked = select_calendars(vec![
            entry("holidays@group.v.calendar.google.com", false, false),
            entry("team@group.calendar.google.com", false, true),
            entry("me@example.com", true, true),
        ]);
        let ids: Vec<&str> = picked.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["me@example.com", "team@group.calendar.google.com"]
        );
    }

    #[test]
    fn falls_back_to_the_primary_calendar_when_nothing_is_selected() {
        let picked = select_calendars(vec![entry("hidden@example.com", false, false)]);
        let ids: Vec<&str> = picked.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["primary"]);
    }

    #[test]
    fn prefers_the_user_overridden_calendar_name() {
        let calendar: CalendarListEntry = serde_json::from_str(
            r#"{"id":"fixture-family@group.calendar.google.com","summary":"Familie","summaryOverride":"Privat"}"#,
        )
        .expect("calendar list entry");
        assert_eq!(calendar_name(&calendar), "Privat");
    }

    #[test]
    fn deduplicates_the_same_invite_across_calendars() {
        let make = |cal: &str| {
            map_event(
                "acc",
                &meta(cal),
                GoogleEvent {
                    id: "evt".into(),
                    ical_uid: Some("uid-shared@google.com".into()),
                    status: None,
                    summary: Some("Planung".into()),
                    description: None,
                    location: None,
                    start: Some(timed("2026-07-14T16:00:00Z")),
                    end: Some(timed("2026-07-14T17:00:00Z")),
                    attendees: vec![],
                    transparency: None,
                    ..Default::default()
                },
            )
            .expect("maps")
        };
        let deduped = dedupe_same_occurrence(vec![
            make("primary"),
            make("team@group.calendar.google.com"),
        ]);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].calendar_id, "primary");
    }

    #[test]
    fn keeps_every_instance_of_a_recurring_event() {
        let make = |id: &str, start: &str, end: &str| {
            map_event(
                "acc",
                &meta("work@group.calendar.google.com"),
                GoogleEvent {
                    id: id.into(),
                    ical_uid: Some("shift-series@google.com".into()),
                    status: None,
                    summary: Some("Arbeitsplan".into()),
                    description: None,
                    location: None,
                    start: Some(timed(start)),
                    end: Some(timed(end)),
                    attendees: vec![],
                    transparency: None,
                    ..Default::default()
                },
            )
            .expect("maps")
        };
        let deduped = dedupe_same_occurrence(vec![
            make("instance-1", "2026-08-10T08:00:00Z", "2026-08-10T16:00:00Z"),
            make("instance-2", "2026-08-11T08:00:00Z", "2026-08-11T16:00:00Z"),
        ]);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn events_url_percent_encodes_calendar_ids() {
        let mut url = reqwest::Url::parse(&format!("{}/calendars/x/events", api_base())).unwrap();
        url.path_segments_mut()
            .unwrap()
            .pop()
            .pop()
            .push("team#contacts@group.v.calendar.google.com")
            .push("events");
        assert_eq!(
            url.as_str(),
            "https://www.googleapis.com/calendar/v3/calendars/team%23contacts@group.v.calendar.google.com/events"
        );
    }
}
