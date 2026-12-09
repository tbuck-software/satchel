//! "This and following" on a server calendar (ADR 0028): journalled before its
//! first write, so a failure or crash between the phases is finished or undone.
//!
//! The server decides what happened. The original is cut only while the new
//! series is seen as written, the new series is removed only while the original
//! still covers the tail, and whatever cannot be proven stops and is shown.

pub(super) mod caldav;
pub(super) mod google;
pub(super) mod outlook;
mod times;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::SaveError;
use crate::db::calendar::{CalendarError, CalendarEventEditState, CalendarEventRecord};
use crate::db::calendar_splits::{SeriesSplitRepository, SeriesSplitRow};

pub(super) use times::{moved_rule, Moved, Shift};

/// Stored, not yet settled: it is finished or undone in the background.
const PENDING: &str = "backend.errors.calendarSplitPending";
/// Stored and halted: the server's state could not be proven.
const ATTENTION: &str = "backend.errors.calendarSplitAttention";
/// Another change owns the series: nothing of this one was stored.
const LOCKED: &str = "backend.errors.calendarSeriesLocked";
pub(super) const WRITE_FAILED: &str = "backend.errors.calendarRemoteWriteFailed";
pub(super) const READ_ONLY: &str = "backend.errors.calendarEventReadOnly";
const RICH_DESCRIPTION: &str = "backend.errors.calendarRichDescriptionReadOnly";

/// One split runs at a time: the foreground call and the worker share rows.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PLANNED: &str = "planned";
const CREATED: &str = "created";
const TRUNCATED: &str = "truncated";
const REVERTING: &str = "reverting";
const REVERTED: &str = "reverted";

const HALT_ATTENTION: &str = "attention";

/// What a provider needs to carry out, resume or undo one split.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub(super) enum SplitPlan {
    Google(google::Plan),
    Outlook(outlook::Plan),
    Caldav(caldav::Plan),
}

impl SplitPlan {
    fn provider(&self) -> &'static str {
        match self {
            Self::Google(_) => "google",
            Self::Outlook(_) => "outlook",
            Self::Caldav(_) => "caldav",
        }
    }

    /// A deletion only cuts; there is no new series.
    fn creates(&self) -> bool {
        match self {
            Self::Google(plan) => plan.next.is_some(),
            Self::Outlook(plan) => plan.next.is_some(),
            Self::Caldav(plan) => plan.next.is_some(),
        }
    }

    /// The operation id: the journal row's, and the mark on the cut series.
    fn op(&self) -> &str {
        match self {
            Self::Google(plan) => &plan.op,
            Self::Outlook(plan) => &plan.marker,
            Self::Caldav(plan) => &plan.op,
        }
    }

    fn calendar_ref(&self) -> &str {
        match self {
            Self::Google(plan) => &plan.calendar_id,
            Self::Outlook(plan) => &plan.calendar_id,
            Self::Caldav(plan) => &plan.collection,
        }
    }

    fn master_ref(&self) -> &str {
        match self {
            Self::Google(plan) => &plan.master_id,
            Self::Outlook(plan) => &plan.master_id,
            Self::Caldav(plan) => &plan.uid,
        }
    }

    /// The first date of the new series, as an instant.
    fn split_at(&self) -> String {
        match self {
            Self::Google(plan) => plan.boundary,
            Self::Caldav(plan) => plan.boundary,
            Self::Outlook(plan) => plan
                .boundary_day
                .and_hms_opt(0, 0, 0)
                .map_or_else(Utc::now, |at| at.and_utc()),
        }
        .to_rfc3339()
    }

    fn next_ref(&self) -> Option<String> {
        match self {
            Self::Google(plan) => plan.next.as_ref().map(|next| next.id.clone()),
            Self::Outlook(plan) => plan.next.as_ref().and_then(|next| next.id.clone()),
            Self::Caldav(plan) => plan.next.as_ref().map(|next| next.uid.clone()),
        }
    }
}

/// The original series as the server has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Original {
    /// The version the split was planned against.
    Intact,
    /// Somebody changed it since; `covers`: its dates are still the planned ones.
    Changed {
        covers: bool,
    },
    /// Cut by this operation.
    Cut,
    /// It ends before the split, but this operation did not do it.
    CutElsewhere,
    Gone,
}

impl Original {
    fn seen(self) -> &'static str {
        match self {
            Self::Intact => "uncut",
            Self::Changed { .. } => "changed",
            Self::Cut => "cut",
            Self::CutElsewhere => "cut_elsewhere",
            Self::Gone => "gone",
        }
    }
}

/// The new series as the server has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Continuation {
    Absent,
    /// There, and as this operation left it.
    Ours,
    /// There, but changed since, or never seen as written.
    Changed,
}

impl Continuation {
    fn seen(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Ours => "present",
            Self::Changed => "changed",
        }
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    /// The server said no; the same request would be refused again.
    Refused(&'static str),
    /// Temporary or unknown outcome.
    Later(String),
    /// Going on could lose or duplicate events.
    Unproven(&'static str),
}

enum Remote {
    Google(google::Remote),
    Outlook(outlook::Remote),
    Caldav(caldav::Remote),
}

macro_rules! each {
    ($self:expr, $remote:ident => $body:expr) => {
        match $self {
            Remote::Google($remote) => $body,
            Remote::Outlook($remote) => $body,
            Remote::Caldav($remote) => $body,
        }
    };
}

impl Remote {
    async fn connect(
        pool: &SqlitePool,
        account_id: &str,
        plan: SplitPlan,
    ) -> Result<Self, Failure> {
        Ok(match plan {
            SplitPlan::Google(plan) => {
                Self::Google(google::Remote::connect(pool, account_id, plan).await?)
            }
            SplitPlan::Outlook(plan) => {
                Self::Outlook(outlook::Remote::connect(pool, account_id, plan).await?)
            }
            SplitPlan::Caldav(plan) => {
                Self::Caldav(caldav::Remote::connect(pool, account_id, plan).await?)
            }
        })
    }

    fn plan(&self) -> SplitPlan {
        match self {
            Self::Google(remote) => SplitPlan::Google(remote.plan.clone()),
            Self::Outlook(remote) => SplitPlan::Outlook(remote.plan.clone()),
            Self::Caldav(remote) => SplitPlan::Caldav(remote.plan.clone()),
        }
    }

    fn changed_key(&self) -> &'static str {
        match self {
            Self::Google(_) => "backend.errors.googleEventChangedRemotely",
            Self::Outlook(_) => "backend.errors.outlookEventChangedRemotely",
            Self::Caldav(_) => "backend.errors.calendarEventChanged",
        }
    }

    async fn original(&mut self) -> Result<Original, Failure> {
        each!(self, remote => remote.original().await)
    }

    async fn continuation(&mut self) -> Result<Continuation, Failure> {
        each!(self, remote => remote.continuation().await)
    }

    /// Create the new series with its exceptions. Repeatable.
    async fn create(&mut self) -> Result<(), Failure> {
        each!(self, remote => remote.create().await)
    }

    /// Catch up on what cutting the original could take along.
    async fn before_cut(&mut self) -> Result<(), Failure> {
        match self {
            Self::Google(remote) => remote.before_cut().await,
            Self::Outlook(remote) => remote.before_cut().await,
            Self::Caldav(_) => Ok(()),
        }
    }

    /// End the original before the split, guarded and marked.
    async fn cut(&mut self) -> Result<(), Failure> {
        each!(self, remote => remote.cut().await)
    }

    /// Tidy up the cut original. Repeatable.
    async fn finish(&mut self) -> Result<(), Failure> {
        match self {
            Self::Google(remote) => remote.finish().await,
            Self::Outlook(remote) => remote.finish().await,
            Self::Caldav(_) => Ok(()),
        }
    }

    /// Remove the new series, if it is still as this operation left it.
    async fn discard(&mut self) -> Result<(), Failure> {
        each!(self, remote => remote.discard().await)
    }

    async fn refresh_mirror(&mut self, pool: &SqlitePool, account_id: &str) {
        each!(self, remote => remote.refresh_mirror(pool, account_id).await)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settled {
    Done,
    Reverted(&'static str),
    Pending,
    Attention,
}

/// Why the steps cannot go on.
enum Halt {
    Wait(String),
    Unproven(&'static str),
    Journal(CalendarError),
}

/// A failed read, cleanup or undo: nothing about it settles the split.
impl From<Failure> for Halt {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Later(error) => Self::Wait(error),
            Failure::Refused(key) | Failure::Unproven(key) => Self::Unproven(key),
        }
    }
}

impl From<CalendarError> for Halt {
    fn from(error: CalendarError) -> Self {
        Self::Journal(error)
    }
}

fn static_key(key: Option<&str>) -> &'static str {
    [
        "backend.errors.googleEventChangedRemotely",
        "backend.errors.outlookEventChangedRemotely",
        "backend.errors.calendarEventChanged",
        READ_ONLY,
        RICH_DESCRIPTION,
    ]
    .into_iter()
    .find(|known| Some(*known) == key)
    .unwrap_or(WRITE_FAILED)
}

struct Run<'a> {
    repository: SeriesSplitRepository<'a>,
    row: SeriesSplitRow,
    remote: Remote,
    creates: bool,
}

impl Run<'_> {
    async fn store(&mut self) -> Result<(), CalendarError> {
        let plan = self.remote.plan();
        self.row.next_ref = plan.next_ref();
        self.row.plan_json = serde_json::to_string(&plan).map_err(unreadable)?;
        self.repository.save(&self.row).await
    }

    async fn original(&mut self) -> Result<Original, Halt> {
        let original = self.remote.original().await?;
        self.row.original_seen = original.seen().into();
        self.row.original_seen_at = Some(Utc::now().to_rfc3339());
        Ok(original)
    }

    async fn continuation(&mut self) -> Result<Continuation, Halt> {
        if !self.creates {
            self.row.next_seen = "none".into();
            return Ok(Continuation::Absent);
        }
        let next = self.remote.continuation().await?;
        self.row.next_seen = next.seen().into();
        self.row.next_seen_at = Some(Utc::now().to_rfc3339());
        Ok(next)
    }

    fn unknown_next(&mut self) {
        self.row.next_seen = "unknown".into();
        self.row.next_seen_at = None;
    }

    fn revert(&mut self, key: &str) {
        self.row.state = REVERTING.into();
        self.row.error_key = Some(key.into());
    }

    /// The outcome of a forward write: a refusal turns the split back.
    fn wrote(&mut self, outcome: Result<(), Failure>, next: &str) -> Result<(), Halt> {
        match outcome {
            Ok(()) => self.row.state = next.into(),
            Err(Failure::Refused(key)) => self.revert(key),
            Err(failure) => return Err(failure.into()),
        }
        Ok(())
    }

    /// Run the journalled steps until the split is settled. Every state is
    /// stored before the write that follows it.
    async fn steps(&mut self) -> Result<Settled, Halt> {
        loop {
            match self.row.state.as_str() {
                PLANNED => {
                    if self.original().await? == Original::Intact {
                        self.unknown_next();
                        self.store().await?;
                        let created = self.remote.create().await;
                        self.wrote(created, CREATED)?;
                    } else {
                        self.revert(self.remote.changed_key());
                    }
                }
                CREATED => match self.original().await? {
                    Original::Cut => self.row.state = TRUNCATED.into(),
                    Original::CutElsewhere => {
                        self.continuation().await?;
                        return Err(Halt::Unproven("cut by another change"));
                    }
                    // The new series may be the only copy left.
                    Original::Gone if self.creates => {
                        self.continuation().await?;
                        return Err(Halt::Unproven("the original is gone"));
                    }
                    Original::Gone => return Ok(Settled::Done),
                    Original::Changed { .. } => self.revert(self.remote.changed_key()),
                    Original::Intact => self.cut().await?,
                },
                TRUNCATED => {
                    // Nothing is cleaned up unless the original is read as cut by
                    // this operation, as planned.
                    match self.original().await? {
                        Original::Cut => self.remote.finish().await?,
                        Original::Gone => {}
                        _ => return Err(Halt::Unproven("the original is not cut as planned")),
                    }
                    let original = self.original().await?;
                    let next = self.continuation().await?;
                    let ended = matches!(original, Original::Cut | Original::Gone);
                    if !ended || (self.creates && next == Continuation::Absent) {
                        return Err(Halt::Unproven("the halves are not as expected"));
                    }
                    return Ok(Settled::Done);
                }
                REVERTING => {
                    if let Some(settled) = self.undo().await? {
                        return Ok(settled);
                    }
                }
                _ => return Err(Halt::Unproven("unknown journal state")),
            }
            self.store().await?;
        }
    }

    /// Phase two, once the new series is seen as written.
    async fn cut(&mut self) -> Result<(), Halt> {
        if self.creates {
            match self.continuation().await? {
                Continuation::Ours => {}
                Continuation::Absent => {
                    self.revert(self.remote.changed_key());
                    return Ok(());
                }
                Continuation::Changed => {
                    return Err(Halt::Unproven("the new series was changed"));
                }
            }
        }
        let prepared = self.remote.before_cut().await;
        self.store().await?;
        if prepared.is_err() {
            return self.wrote(prepared, CREATED);
        }
        self.row.original_seen = "unknown".into();
        self.row.original_seen_at = None;
        self.store().await?;
        let cut = self.remote.cut().await;
        self.wrote(cut, TRUNCATED)
    }

    /// Take back what was written; `None` to go on with the next state.
    async fn undo(&mut self) -> Result<Option<Settled>, Halt> {
        let key = static_key(self.row.error_key.as_deref());
        let original = self.original().await?;
        let next = self.continuation().await?;
        match original {
            // The cut landed after all (a lost answer): keep both halves.
            Original::Cut if self.creates && next == Continuation::Absent => {
                Err(Halt::Unproven("cut, and the new series is gone"))
            }
            Original::Cut => {
                self.row.state = TRUNCATED.into();
                Ok(None)
            }
            Original::CutElsewhere if !self.creates => Err(Halt::Unproven("cut by another change")),
            // Nothing to take back, and the original is there as before.
            Original::Intact | Original::Changed { .. } if next == Continuation::Absent => {
                Ok(Some(Settled::Reverted(key)))
            }
            _ if next == Continuation::Absent => {
                Err(Halt::Unproven("neither half is there as it should be"))
            }
            // Only while the original still covers the tail, and only ours.
            Original::Intact | Original::Changed { covers: true } if next == Continuation::Ours => {
                self.unknown_next();
                self.store().await?;
                self.remote.discard().await?;
                if self.continuation().await? != Continuation::Absent {
                    return Err(Halt::Unproven("the new series is still there"));
                }
                Ok(Some(Settled::Reverted(key)))
            }
            _ => Err(Halt::Unproven("neither half may be removed")),
        }
    }
}

fn unreadable(error: serde_json::Error) -> CalendarError {
    CalendarError::Persistence(sqlx::Error::Protocol(error.to_string()))
}

fn backoff(attempts: i64) -> Duration {
    Duration::seconds((60_i64 << attempts.clamp(0, 6)).min(3600))
}

/// Take one journalled split as far as it goes. The caller holds [`RUNNING`].
async fn advance(pool: &SqlitePool, row: SeriesSplitRow) -> Result<Settled, CalendarError> {
    let repository = SeriesSplitRepository::new(pool);
    let plan: SplitPlan = serde_json::from_str(&row.plan_json).map_err(unreadable)?;
    let creates = plan.creates();
    let remote = match Remote::connect(pool, &row.account_id, plan).await {
        Ok(remote) => remote,
        Err(failure) => {
            tracing::warn!(?failure, split = %row.id, "series split cannot connect");
            repository
                .postpone(&row.id, Utc::now() + backoff(row.attempts))
                .await?;
            return Ok(Settled::Pending);
        }
    };
    let mut run = Run {
        repository,
        row,
        remote,
        creates,
    };
    let settled = match run.steps().await {
        Ok(settled) => settled,
        Err(Halt::Wait(error)) => {
            tracing::warn!(%error, split = %run.row.id, "series split waits");
            Settled::Pending
        }
        Err(Halt::Unproven(reason)) => {
            tracing::warn!(reason, split = %run.row.id, "series split needs attention");
            Settled::Attention
        }
        Err(Halt::Journal(error)) => return Err(error),
    };
    match settled {
        Settled::Done => run.repository.delete(&run.row.id).await?,
        Settled::Reverted(key) => {
            run.row.state = REVERTED.into();
            run.row.error_key = Some(key.into());
            run.store().await?;
        }
        Settled::Pending => {
            run.store().await?;
            run.repository
                .postpone(&run.row.id, Utc::now() + backoff(run.row.attempts))
                .await?;
        }
        Settled::Attention => {
            run.row.halted = Some(HALT_ATTENTION.into());
            run.store().await?;
        }
    }
    if settled != Settled::Pending {
        run.remote.refresh_mirror(pool, &run.row.account_id).await;
    }
    Ok(settled)
}

/// Journal a planned split and carry it out now.
pub(super) async fn run(
    pool: &SqlitePool,
    event: &CalendarEventRecord,
    next_uid: Option<String>,
    plan: SplitPlan,
) -> Result<(), SaveError> {
    let row = SeriesSplitRow {
        id: plan.op().to_string(),
        account_id: event.account_id.clone(),
        provider: plan.provider().into(),
        calendar_ref: plan.calendar_ref().to_string(),
        series_uid: event.uid.clone(),
        next_uid,
        master_ref: plan.master_ref().to_string(),
        next_ref: plan.next_ref(),
        title: event.title.clone(),
        state: if plan.creates() { PLANNED } else { CREATED }.into(),
        halted: None,
        original_seen: "unknown".into(),
        next_seen: if plan.creates() { "absent" } else { "none" }.into(),
        original_seen_at: None,
        next_seen_at: None,
        split_at: Some(plan.split_at()),
        plan_json: serde_json::to_string(&plan).map_err(unreadable)?,
        error_key: None,
        attempts: 0,
    };
    let _running = RUNNING.lock().await;
    let repository = SeriesSplitRepository::new(pool);
    let taken = repository
        .locking(&row.account_id, &row.provider)
        .await?
        .iter()
        .any(|other| other.calendar_ref == row.calendar_ref && other.master_ref == row.master_ref);
    if taken {
        return Err(SaveError::Validation(LOCKED));
    }
    repository.insert(&row).await?;
    let id = row.id.clone();
    match advance(pool, row).await? {
        Settled::Done => Ok(()),
        // Told to the caller now, so there is nothing left to report later.
        Settled::Reverted(key) => {
            repository.delete(&id).await?;
            Err(SaveError::Validation(key))
        }
        Settled::Pending => Err(SaveError::Validation(PENDING)),
        Settled::Attention => Err(SaveError::Validation(ATTENTION)),
    }
}

/// A pending split owns its series: settle it before anything else writes there.
pub(super) async fn settle_before_write(
    pool: &SqlitePool,
    existing: &CalendarEventEditState,
) -> Result<(), SaveError> {
    let event = &existing.event;
    if event.source == "local" {
        return Ok(());
    }
    let repository = SeriesSplitRepository::new(pool);
    let mut rows = repository.locking(&event.account_id, &event.source).await?;
    rows.retain(|row| Some(row.calendar_ref.as_str()) == event.collection_href.as_deref());
    if rows.is_empty() {
        return Ok(());
    }
    let touched = if event.source == "outlook" {
        // Graph names every occurrence anew: only its series master matches.
        match existing.remote_href.as_deref() {
            Some(remote_id) if event.recurrence_instance >= 1 => {
                outlook::locking_split(pool, &event.account_id, remote_id, &rows)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "series of an Outlook event unknown");
                        SaveError::Validation(WRITE_FAILED)
                    })?
            }
            _ => None,
        }
    } else {
        rows.iter()
            .find(|row| {
                row.series_uid == event.uid || row.next_uid.as_deref() == Some(event.uid.as_str())
            })
            .map(|row| row.id.clone())
    };
    let Some(touched) = touched else {
        return Ok(());
    };
    let _running = RUNNING.lock().await;
    match repository.get(&touched).await? {
        Some(row) if row.state != REVERTED => match row.halted.as_deref() {
            None => {
                if matches!(
                    advance(pool, row).await?,
                    Settled::Pending | Settled::Attention
                ) {
                    return Err(SaveError::Validation(LOCKED));
                }
            }
            Some(HALT_ATTENTION) => return Err(SaveError::Validation(LOCKED)),
            // Released by the user in the meantime.
            Some(_) => return Ok(()),
        },
        _ => {}
    }
    // The event being edited was read before the split settled.
    Err(CalendarError::EventChanged.into())
}

/// Resume every split that is due. Returns how many stopped waiting.
pub async fn resume_pending(pool: &SqlitePool, now: DateTime<Utc>) -> Result<usize, CalendarError> {
    let repository = SeriesSplitRepository::new(pool);
    let mut settled = 0;
    for id in repository.due(now).await? {
        let _running = RUNNING.lock().await;
        let Some(row) = repository.get(&id).await? else {
            continue;
        };
        if row.state == REVERTED || row.halted.is_some() {
            continue;
        }
        match advance(pool, row).await {
            Ok(Settled::Pending) => {}
            Ok(_) => settled += 1,
            Err(error) => tracing::warn!(%error, split = %id, "series split could not resume"),
        }
    }
    Ok(settled)
}

/// Titles of changes that were undone in the background, once each.
pub async fn take_reverted(pool: &SqlitePool) -> Result<Vec<String>, CalendarError> {
    SeriesSplitRepository::new(pool).take_reverted().await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/calendar/"))]
#[serde(rename_all = "snake_case")]
pub enum SeriesSplitProgress {
    /// Retried in the background; the series is locked.
    Pending,
    /// Halted, still locked.
    Attention,
    /// Given up by the user; the series is free again.
    Stopped,
    /// Stopped, then hidden; kept for the record.
    Dismissed,
}

/// An unfinished split, with what was last seen of each half on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/calendar/"))]
pub struct SeriesSplitStatus {
    pub id: String,
    pub title: String,
    pub progress: SeriesSplitProgress,
    /// `uncut`, `changed`, `cut`, `cut_elsewhere`, `gone` or `unknown`.
    pub original: String,
    /// `present`, `changed`, `absent`, `unknown` or `none` (a deletion).
    pub continuation: String,
    /// When each half was last read from the server.
    pub original_seen_at: Option<String>,
    pub continuation_seen_at: Option<String>,
    /// The calendar both halves live in.
    pub calendar: String,
    /// The first date of the new series.
    pub split_at: Option<String>,
}

pub async fn unfinished(
    pool: &SqlitePool,
    include_dismissed: bool,
) -> Result<Vec<SeriesSplitStatus>, CalendarError> {
    let repository = SeriesSplitRepository::new(pool);
    let mut statuses = Vec::new();
    for row in repository.unfinished(include_dismissed).await? {
        let calendar = match repository.calendar_name(&row).await? {
            Some(name) => name,
            // A CalDAV collection is known by its address only.
            None => row
                .calendar_ref
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string(),
        };
        statuses.push(SeriesSplitStatus {
            progress: match row.halted.as_deref() {
                None => SeriesSplitProgress::Pending,
                Some(HALT_ATTENTION) => SeriesSplitProgress::Attention,
                Some("dismissed") => SeriesSplitProgress::Dismissed,
                Some(_) => SeriesSplitProgress::Stopped,
            },
            id: row.id,
            title: row.title,
            original: row.original_seen,
            continuation: row.next_seen,
            original_seen_at: row.original_seen_at,
            continuation_seen_at: row.next_seen_at,
            calendar,
            split_at: row.split_at,
        });
    }
    Ok(statuses)
}

/// Stop retrying a split and release its series. Nothing is written remotely.
pub async fn stop(pool: &SqlitePool, id: &str) -> Result<(), CalendarError> {
    let _running = RUNNING.lock().await;
    SeriesSplitRepository::new(pool).stop(id).await
}

/// Hide a stopped split.
pub async fn dismiss(pool: &SqlitePool, id: &str) -> Result<(), CalendarError> {
    SeriesSplitRepository::new(pool).dismiss(id).await
}

#[cfg(test)]
mod tests;
