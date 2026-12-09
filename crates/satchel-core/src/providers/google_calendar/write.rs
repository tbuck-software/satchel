//! Event writes to Google Calendar: create, change, delete and answer.
//!
//! Every call needs the `calendar.events` grant, which a Gmail account only
//! holds after it was asked for it. A refusal for the lack of it is
//! [`WriteError::NotGranted`], which the UI turns into a prompt to grant it.
use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;

use super::{api_base, map_event, CalendarMeta, MappedEvent};
use crate::calendar::reminders;
use crate::db::calendar::GoogleCalendarEvent;
use crate::utils::oauth::{
    access_token_from_account_config, google_scope_granted, OAuthProvider, GOOGLE_CALENDAR_SCOPE,
    GOOGLE_CALENDAR_WRITE_SCOPE,
};

/// Whether this Gmail config holds the grants for writing events: the events
/// scope, and the read scope the mirror needs to show the result.
pub fn write_granted(config_json: &str) -> bool {
    google_scope_granted(config_json, GOOGLE_CALENDAR_WRITE_SCOPE) == Some(true)
        && google_scope_granted(config_json, GOOGLE_CALENDAR_SCOPE) == Some(true)
}

/// A Gmail account whose token never recorded its grants, which already
/// mirrors a Google calendar: it must be asked for write access, not have
/// its new events kept locally.
pub async fn legacy_mirror(pool: &SqlitePool, account_id: &str, config_json: &str) -> bool {
    let gmail = crate::utils::oauth::load_stored_oauth(config_json)
        .ok()
        .and_then(|stored| stored.provider)
        .is_some_and(|provider| provider.eq_ignore_ascii_case(OAuthProvider::Gmail.as_str()));
    gmail
        && crate::utils::oauth::google_calendar_read_granted(config_json).is_none()
        && crate::db::calendar::CalendarRepository::new(pool)
            .has_google_mirror(account_id)
            .await
            .unwrap_or(false)
}

/// Whether this is a Gmail account that syncs its Google calendar (read access
/// granted, or write access, which implies it).
pub fn calendar_connected(config_json: &str) -> bool {
    crate::utils::oauth::load_stored_oauth(config_json)
        .ok()
        .and_then(|stored| stored.provider)
        .is_some_and(|provider| provider.eq_ignore_ascii_case(OAuthProvider::Gmail.as_str()))
        && crate::utils::oauth::google_calendar_read_granted(config_json) == Some(true)
}

/// Why a write did not reach Google.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The account never granted `calendar.events`, or Google says its token lacks it.
    #[error("google calendar write access was not granted")]
    NotGranted,
    /// The event's etag is no longer the one the mirror saw.
    #[error("the event changed on the server")]
    Changed,
    #[error("the event is gone on the server")]
    Gone,
    /// The account may not change the event (a meeting it only attends, a read-only calendar).
    #[error("the server does not let this account change the event")]
    Forbidden,
    /// Popups plus the reminders the editor leaves alone exceed Google's five.
    #[error("google keeps at most five reminders per event")]
    TooManyReminders,
    #[error("{0}")]
    Remote(String),
}

/// The fields of an event as the editor sends them.
#[derive(Debug, Clone)]
pub struct EventFields<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub all_day: bool,
    pub zone: Tz,
    /// Guests of a new event; an existing event keeps its own.
    pub attendees: &'a [String],
    /// `None` leaves the reminders as they are.
    pub reminders: Option<&'a [i64]>,
    /// RRULE (and related) lines of a new series.
    pub recurrence: Option<&'a [String]>,
}

/// The stored row, as far as an edit compares against it.
#[derive(Debug, Clone)]
pub struct MirroredView<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub all_day: bool,
    pub rich_description: bool,
    pub reminders: Option<Vec<i64>>,
}

/// An event Google returned for a write, with the calendar it lives in.
#[derive(Debug, Clone)]
pub(crate) struct WrittenEvent {
    pub event: MappedEvent,
}

impl WrittenEvent {
    pub fn as_row(&self) -> GoogleCalendarEvent<'_> {
        GoogleCalendarEvent {
            id: &self.event.id,
            uid: &self.event.uid,
            title: &self.event.title,
            description: self.event.description.as_deref(),
            location: self.event.location.as_deref(),
            starts_at: &self.event.starts_at,
            ends_at: &self.event.ends_at,
            all_day: self.event.all_day,
            attendees_json: &self.event.attendees_json,
            calendar_id: &self.event.calendar_id,
            transparent: self.event.transparent,
            remote_href: &self.event.remote_href,
            etag: self.event.etag.as_deref(),
            read_only: self.event.read_only,
            recurrence_instance: self.event.recurrence_instance,
            rich_description: self.event.rich_description,
            reminders_json: self.event.reminders_json.as_deref(),
            response_status: self.event.response_status.as_deref(),
        }
    }
}

fn blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// `start` or `end` of an event.
pub(crate) fn time_json(at: DateTime<Utc>, all_day: bool, zone: Tz) -> Value {
    if all_day {
        json!({ "date": at.format("%Y-%m-%d").to_string() })
    } else {
        json!({
            "dateTime": at.with_timezone(&zone).to_rfc3339_opts(SecondsFormat::Secs, false),
            "timeZone": zone.name(),
        })
    }
}

fn stored_text(at: DateTime<Utc>, all_day: bool) -> String {
    if all_day {
        at.format("%Y-%m-%d").to_string()
    } else {
        at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    }
}

/// The POST body of a new event. Guests go along only when invitations are
/// wanted: Google mails an invitation to everyone on the list.
pub fn create_body(fields: &EventFields<'_>, invite: bool, id: &str) -> Value {
    let mut body = json!({
        "id": id,
        "summary": fields.title,
        "start": time_json(fields.starts_at, fields.all_day, fields.zone),
        "end": time_json(fields.ends_at, fields.all_day, fields.zone),
    });
    if let Some(description) = blank(fields.description) {
        body["description"] = json!(description);
    }
    if let Some(location) = blank(fields.location) {
        body["location"] = json!(location);
    }
    if invite && !fields.attendees.is_empty() {
        body["attendees"] = Value::Array(
            fields
                .attendees
                .iter()
                .map(|address| json!({ "email": address }))
                .collect(),
        );
    }
    if let Some(minutes) = fields.reminders {
        body["reminders"] = reminders::google_reminders(minutes);
    }
    if let Some(rules) = fields.recurrence {
        body["recurrence"] = json!(rules);
    }
    body
}

/// The PATCH body: only what the editor changed.
pub fn patch_body(previous: &MirroredView<'_>, fields: &EventFields<'_>) -> Value {
    let mut patch = Map::new();
    if fields.title != previous.title {
        patch.insert("summary".into(), json!(fields.title));
    }
    if !previous.rich_description && blank(fields.description) != blank(previous.description) {
        // An empty string clears it.
        patch.insert(
            "description".into(),
            json!(blank(fields.description).unwrap_or_default()),
        );
    }
    if blank(fields.location) != blank(previous.location) {
        patch.insert(
            "location".into(),
            json!(blank(fields.location).unwrap_or_default()),
        );
    }
    if fields.all_day != previous.all_day
        || stored_text(fields.starts_at, fields.all_day) != previous.starts_at
        || stored_text(fields.ends_at, fields.all_day) != previous.ends_at
    {
        patch.insert(
            "start".into(),
            time_json(fields.starts_at, fields.all_day, fields.zone),
        );
        patch.insert(
            "end".into(),
            time_json(fields.ends_at, fields.all_day, fields.zone),
        );
    }
    // A date move alone leaves `reminders` out, yet Google counts them from
    // the new date's midnight: the stored ones are written again.
    if let Some(minutes) = fields.reminders.or(previous.reminders.as_deref()) {
        if (fields.reminders.is_some() && previous.reminders.as_deref() != Some(minutes))
            || moves_all_day_reminders(previous.all_day, previous.starts_at, fields, minutes)
        {
            patch.insert("reminders".into(), reminders::google_reminders(minutes));
        }
    }
    if let Some(rules) = fields.recurrence {
        patch.insert("recurrence".into(), json!(rules));
    }
    Value::Object(patch)
}

/// A date move over a clock change alters what Google must be told.
fn moves_all_day_reminders(
    was_all_day: bool,
    previous_start: &str,
    fields: &EventFields<'_>,
    leads: &[i64],
) -> bool {
    was_all_day
        && fields.all_day
        && previous_start.parse().is_ok_and(|from| {
            reminders::all_day_shifts(from, fields.starts_at.date_naive(), leads, &reminders::Wall)
        })
}

/// Whether the editor changed a description with markup it cannot write back.
pub fn changes_rich_description(previous: &MirroredView<'_>, fields: &EventFields<'_>) -> bool {
    previous.rich_description && blank(fields.description) != blank(previous.description)
}

/// A session for one account: client, base URL and a token that may write.
pub struct Session {
    account_id: String,
    client: reqwest::Client,
    base: String,
    token: String,
    own: Vec<String>,
    /// Zones of the calendars looked up, for reading all-day reminders back.
    zones: std::sync::Mutex<std::collections::HashMap<String, Option<Tz>>>,
}

impl Session {
    pub async fn connect(pool: &SqlitePool, account_id: &str) -> Result<Self, WriteError> {
        let config = crate::utils::oauth::fresh_account_config_for_provider(
            pool,
            account_id,
            OAuthProvider::Gmail,
        )
        .await
        .map_err(|error| WriteError::Remote(error.encoded()))?;
        if !write_granted(&config) {
            return Err(WriteError::NotGranted);
        }
        let token = access_token_from_account_config(OAuthProvider::Gmail, &config)
            .await
            .map_err(|error| WriteError::Remote(error.encoded()))?;
        let own = crate::calendar::availability::account_addresses(pool, account_id)
            .await
            .map_err(|error| WriteError::Remote(error.to_string()))?;
        Ok(Self {
            account_id: account_id.to_string(),
            client: crate::utils::http::client(),
            base: api_base(),
            token,
            own,
            zones: Default::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_tests(account_id: &str, base: String) -> Self {
        Self {
            account_id: account_id.to_string(),
            client: reqwest::Client::new(),
            base,
            token: "calendar-token".into(),
            own: Vec::new(),
            zones: Default::default(),
        }
    }

    fn zone_of(&self, calendar_id: &str) -> Option<Tz> {
        self.zones
            .lock()
            .ok()
            .and_then(|zones| zones.get(calendar_id).copied().flatten())
    }

    /// The row for an event Google answered with. An all-day event's reminders
    /// are Google's counts back from midnight in the calendar's own zone, and
    /// the calendar's defaults are Google's raw counts too: both come from the
    /// calendar, not from the device or from what is stored.
    pub(crate) async fn mapped(
        &self,
        value: &Value,
        calendar_id: &str,
        fallback: &[i64],
    ) -> Result<WrittenEvent, WriteError> {
        let (zone, defaults) = if value["start"]["date"].is_string() {
            match self.calendar(calendar_id).await {
                Ok(entry) => (entry.zone(), entry.default_minutes()),
                Err(_) => (self.zone_of(calendar_id), fallback.to_vec()),
            }
        } else {
            (None, fallback.to_vec())
        };
        written(
            &self.account_id,
            value,
            calendar_id,
            &defaults,
            &self.own,
            zone,
        )
    }

    fn events_url(
        &self,
        calendar_id: &str,
        event_id: Option<&str>,
        query: &[(&str, &str)],
    ) -> Result<reqwest::Url, WriteError> {
        let mut url = reqwest::Url::parse(&format!("{}/calendars/x/events", self.base))
            .map_err(|error| WriteError::Remote(error.to_string()))?;
        {
            // Calendar and event ids contain `@` and `#`; segments are encoded.
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| WriteError::Remote("invalid calendar URL".into()))?;
            segments.pop().pop().push(calendar_id).push("events");
            if let Some(event_id) = event_id {
                segments.push(event_id);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (name, value) in query {
                pairs.append_pair(name, value);
            }
        }
        Ok(url)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Option<Value>, WriteError> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| {
                WriteError::Remote(format!("google calendar request failed: {error}"))
            })?;
        let status = response.status();
        if status.is_success() {
            let text = response
                .text()
                .await
                .map_err(|error| WriteError::Remote(error.to_string()))?;
            if text.trim().is_empty() {
                return Ok(None);
            }
            return serde_json::from_str(&text).map(Some).map_err(|error| {
                WriteError::Remote(format!("google calendar answer unreadable: {error}"))
            });
        }
        let body = response.text().await.unwrap_or_default();
        Err(refusal(status.as_u16(), &body))
    }

    async fn event(
        &self,
        request: reqwest::RequestBuilder,
        calendar_id: &str,
        fallback: &[i64],
    ) -> Result<WrittenEvent, WriteError> {
        let value = self.send(request).await?.ok_or_else(|| {
            WriteError::Remote("google calendar answered without an event".into())
        })?;
        self.mapped(&value, calendar_id, fallback).await
    }

    /// The account's calendar list entry for `calendar_id`.
    async fn calendar(&self, calendar_id: &str) -> Result<super::CalendarListEntry, WriteError> {
        let mut url = reqwest::Url::parse(&format!("{}/users/me/calendarList/x", self.base))
            .map_err(|error| WriteError::Remote(error.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| WriteError::Remote("invalid calendar URL".into()))?
            .pop()
            .push(calendar_id);
        let value = self.send(self.client.get(url)).await?.ok_or_else(|| {
            WriteError::Remote("google calendar answered without a calendar".into())
        })?;
        let entry: super::CalendarListEntry = serde_json::from_value(value).map_err(|error| {
            WriteError::Remote(format!("google calendar answer unreadable: {error}"))
        })?;
        if let Ok(mut zones) = self.zones.lock() {
            zones.insert(calendar_id.to_string(), entry.zone());
            zones.insert(entry.id.clone(), entry.zone());
        }
        Ok(entry)
    }

    /// The account's primary calendar and the reminders it gives events by default.
    pub async fn primary(&self) -> Result<(String, Vec<i64>), WriteError> {
        let entry = self.calendar("primary").await?;
        if !entry.writable() {
            return Err(WriteError::Forbidden);
        }
        Ok((entry.id.clone(), entry.default_minutes()))
    }

    /// The event as Google has it.
    pub async fn get(&self, calendar_id: &str, event_id: &str) -> Result<Value, WriteError> {
        let url = self.events_url(calendar_id, Some(event_id), &[])?;
        self.send(self.client.get(url))
            .await?
            .ok_or_else(|| WriteError::Remote("google calendar answered without an event".into()))
    }

    /// Every item of the calendar's events, or of one series' `instances`.
    pub(crate) async fn list(
        &self,
        calendar_id: &str,
        instances_of: Option<&str>,
        query: &[(&str, &str)],
    ) -> Result<Vec<Value>, WriteError> {
        /// A series needing more pages than this is not read half.
        const MAX_PAGES: usize = 20;
        let mut items = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut url = self.events_url(calendar_id, instances_of, &[])?;
            if instances_of.is_some() {
                url.path_segments_mut()
                    .map_err(|_| WriteError::Remote("invalid calendar URL".into()))?
                    .push("instances");
            }
            {
                let mut pairs = url.query_pairs_mut();
                for (name, value) in query {
                    pairs.append_pair(name, value);
                }
                if let Some(token) = page_token.as_deref() {
                    pairs.append_pair("pageToken", token);
                }
            }
            let page = self.send(self.client.get(url)).await?.ok_or_else(|| {
                WriteError::Remote("google calendar answered without a list".into())
            })?;
            items.extend(page["items"].as_array().cloned().unwrap_or_default());
            match page["nextPageToken"].as_str() {
                Some(token) if !token.is_empty() => page_token = Some(token.to_string()),
                _ => return Ok(items),
            }
        }
        Err(WriteError::Remote(
            "google calendar list does not end".into(),
        ))
    }

    /// POST an event as given; a 409 is the caller's to read.
    pub(crate) async fn insert(
        &self,
        calendar_id: &str,
        body: &Value,
        query: &[(&str, &str)],
    ) -> Result<(), WriteError> {
        let url = self.events_url(calendar_id, None, query)?;
        self.send(self.client.post(url).json(body))
            .await
            .map(|_| ())
    }

    /// PATCH an event, guarded by `etag` when given.
    pub(crate) async fn update(
        &self,
        calendar_id: &str,
        event_id: &str,
        etag: Option<&str>,
        body: &Value,
        notify: bool,
    ) -> Result<(), WriteError> {
        let url = self.events_url(
            calendar_id,
            Some(event_id),
            &[("sendUpdates", if notify { "all" } else { "none" })],
        )?;
        let mut request = self.client.patch(url).json(body);
        if let Some(etag) = etag {
            request = request.header("If-Match", etag);
        }
        self.send(request).await.map(|_| ())
    }

    pub(crate) async fn create(
        &self,
        calendar_id: &str,
        body: &Value,
        invite: bool,
        fallback: &[i64],
    ) -> Result<WrittenEvent, WriteError> {
        let url = self.events_url(
            calendar_id,
            None,
            &[("sendUpdates", if invite { "all" } else { "none" })],
        )?;
        let mut body = body.clone();
        if let Some(date) = body["start"]["date"].as_str().map(str::to_string) {
            convert_popups(&mut body, &date, self.zone_of(calendar_id));
        }
        let body = &body;
        match self
            .event(self.client.post(url).json(body), calendar_id, fallback)
            .await
        {
            Err(WriteError::Remote(error)) if error.contains("status 409") => {
                // A retry of a create that went through: the id is ours.
                let id = body["id"].as_str().unwrap_or_default();
                let value = self.get(calendar_id, id).await?;
                self.mapped(&value, calendar_id, fallback).await
            }
            other => other,
        }
    }

    pub(crate) async fn patch(
        &self,
        calendar_id: &str,
        event_id: &str,
        etag: Option<&str>,
        body: &Value,
        notify: bool,
        fallback: &[i64],
    ) -> Result<WrittenEvent, WriteError> {
        let url = self.events_url(
            calendar_id,
            Some(event_id),
            &[("sendUpdates", if notify { "all" } else { "none" })],
        )?;
        let mut body = body.clone();
        if body.get("reminders").is_some() {
            self.complete_reminders(calendar_id, event_id, &mut body)
                .await?;
        }
        let mut request = self.client.patch(url).json(&body);
        if let Some(etag) = etag {
            request = request.header("If-Match", etag);
        }
        self.event(request, calendar_id, fallback).await
    }

    /// A patch replaces Google's whole override list, while the editor knows
    /// popups only: the other entries go along unchanged.
    async fn complete_reminders(
        &self,
        calendar_id: &str,
        event_id: &str,
        body: &mut Value,
    ) -> Result<(), WriteError> {
        let current = self.get(calendar_id, event_id).await?;
        let calendar = self.calendar(calendar_id).await?;
        let date = match body.get("start") {
            Some(start) => start["date"].as_str(),
            None => current["start"]["date"].as_str(),
        }
        .map(str::to_string);
        if let Some(date) = date {
            convert_popups(body, &date, calendar.zone());
        }
        let others: Vec<Value> = if current["reminders"]["useDefault"].as_bool() == Some(true) {
            calendar
                .default_reminders
                .iter()
                .filter(|reminder| reminder.method.as_deref() != Some("popup"))
                .map(|reminder| json!({ "method": reminder.method, "minutes": reminder.minutes }))
                .collect()
        } else {
            current["reminders"]["overrides"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|entry| entry["method"].as_str() != Some("popup"))
                .cloned()
                .collect()
        };
        if let Some(overrides) = body["reminders"]["overrides"].as_array_mut() {
            overrides.extend(others);
            if overrides.len() > reminders::MAX_REMINDERS {
                return Err(WriteError::TooManyReminders);
            }
        }
        Ok(())
    }

    /// Delete one event; one that is gone already counts as deleted.
    pub async fn delete(
        &self,
        calendar_id: &str,
        event_id: &str,
        etag: Option<&str>,
        notify: bool,
    ) -> Result<(), WriteError> {
        let url = self.events_url(
            calendar_id,
            Some(event_id),
            &[("sendUpdates", if notify { "all" } else { "none" })],
        )?;
        let mut request = self.client.delete(url);
        if let Some(etag) = etag {
            request = request.header("If-Match", etag);
        }
        match self.send(request).await {
            Ok(_) | Err(WriteError::Gone) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Answer an invitation as the account itself. Only the account's own
    /// attendee entry is sent (`attendeesOmitted`), which Google accepts from
    /// any guest, whatever the event lets guests modify.
    pub(crate) async fn respond(
        &self,
        calendar_id: &str,
        event_id: &str,
        response: &str,
        addresses: &[String],
        fallback: &[i64],
    ) -> Result<WrittenEvent, WriteError> {
        let current = self.get(calendar_id, event_id).await?;
        let attendees = current["attendees"].as_array().cloned().unwrap_or_default();
        let ours = |attendee: &Value| {
            attendee["email"].as_str().is_some_and(|email| {
                addresses
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(email.trim()))
            })
        };
        // `self` names the calendar's owner, which on a delegated calendar is
        // somebody else: the entry must also carry one of our addresses.
        let own = attendees
            .iter()
            .find(|attendee| attendee["self"].as_bool() == Some(true) && ours(attendee))
            .or_else(|| attendees.iter().find(|attendee| ours(attendee)))
            .ok_or(WriteError::Forbidden)?;
        let email = own["email"].as_str().ok_or(WriteError::Forbidden)?;
        let etag = current["etag"].as_str();
        self.patch(
            calendar_id,
            event_id,
            etag,
            &json!({
                "attendees": [{ "email": email, "responseStatus": response }],
                "attendeesOmitted": true,
            }),
            true,
            fallback,
        )
        .await
    }
}

fn refusal(status: u16, body: &str) -> WriteError {
    match status {
        401 => WriteError::NotGranted,
        403 if body.contains("insufficientPermissions")
            || body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") =>
        {
            WriteError::NotGranted
        }
        // A quota that passes is no refusal.
        403 if body.contains("rateLimitExceeded") || body.contains("userRateLimitExceeded") => {
            WriteError::Remote("google calendar write failed with status 429".into())
        }
        403 => WriteError::Forbidden,
        404 | 410 => WriteError::Gone,
        412 => WriteError::Changed,
        _ => WriteError::Remote(format!("google calendar write failed with status {status}")),
    }
}

/// The mirror row for an event Google returned.
pub(crate) fn written(
    account_id: &str,
    value: &Value,
    calendar_id: &str,
    fallback: &[i64],
    own: &[String],
    zone: Option<Tz>,
) -> Result<WrittenEvent, WriteError> {
    let event: super::GoogleEvent = serde_json::from_value(value.clone()).map_err(|error| {
        WriteError::Remote(format!("google calendar answer unreadable: {error}"))
    })?;
    let calendar = CalendarMeta {
        id: calendar_id.to_string(),
        // Google just accepted this account's write to the calendar.
        writable: true,
        // The answer says `useDefault` without the numbers; keep what is stored.
        default_reminders: fallback.to_vec(),
        zone,
        own: own.to_vec(),
    };
    let event = map_event(account_id, &calendar, event).ok_or_else(|| {
        WriteError::Remote("google calendar returned an event without a start".into())
    })?;
    Ok(WrittenEvent { event })
}

/// Rewrite the popup minutes of an all-day body into Google's count.
fn convert_popups(body: &mut Value, date: &str, zone: Option<Tz>) {
    let Some(overrides) = body["reminders"]["overrides"].as_array_mut() else {
        return;
    };
    for entry in overrides {
        if let Some(lead) = entry["minutes"].as_i64() {
            if let Some(minutes) = super::all_day_leads(&[lead], date, zone, true).first() {
                entry["minutes"] = json!(minutes);
            }
        }
    }
}

/// A new, valid event id: Google takes lowercase letters a-v and digits.
pub fn new_event_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod tests;
