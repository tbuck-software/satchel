//! "This and following" on a server calendar (ADR 0028): journalled before its
//! first write, so a failure or crash between the phases is finished or undone.
//!
//! Two rules keep the tail from getting lost: the original is cut only while the
//! new series is seen on the server, and the new series is removed only while
//! the original is seen uncut.

pub(super) mod caldav;
pub(super) mod google;
pub(super) mod outlook;
mod times;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::SaveError;
use crate::db::calendar::{CalendarError, CalendarEventRecord};
use crate::db::calendar_splits::{SeriesSplitRepository, SeriesSplitRow};

pub(super) use times::{moved_rule, Moved, Shift};

/// Stored, not yet settled: it is finished or undone in the background.
const PENDING: &str = "backend.errors.calendarSplitPending";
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
}

/// The original series as the server has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Original {
    /// The version the split was planned against.
    Intact,
    /// Somebody changed it since.
    Changed,
    /// It already ends before the split.
    Cut,
    Gone,
}

#[derive(Debug)]
pub(super) enum Failure {
    /// The server said no; the same request would be refused again.
    Refused(&'static str),
    /// Temporary or unknown outcome.
    Later(String),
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

    /// Create the new series with its exceptions. Repeatable.
    async fn create(&mut self) -> Result<(), Failure> {
        each!(self, remote => remote.create().await)
    }

    async fn created(&mut self) -> Result<bool, Failure> {
        each!(self, remote => remote.created().await)
    }

    /// Note in the plan what cutting the original could take along.
    async fn before_cut(&mut self) -> Result<(), Failure> {
        match self {
            Self::Outlook(remote) => remote.before_cut().await,
            Self::Google(_) | Self::Caldav(_) => Ok(()),
        }
    }

    /// End the original before the split, guarded by the planned version.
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

/// Run the journalled steps until the split is settled or has to wait. Every
/// state is stored before the write that follows it.
async fn drive(
    repository: &SeriesSplitRepository<'_>,
    row: &mut SeriesSplitRow,
    remote: &mut Remote,
    creates: bool,
) -> Result<Settled, CalendarError> {
    macro_rules! attempt {
        ($step:expr) => {
            match $step.await {
                Ok(value) => value,
                Err(Failure::Later(error)) => {
                    tracing::warn!(%error, split = %row.id, "series split waits");
                    return Ok(Settled::Pending);
                }
                // What cannot even be read is left as it is.
                Err(Failure::Refused(key)) => return Ok(Settled::Reverted(key)),
            }
        };
    }
    macro_rules! write {
        ($step:expr, $next:expr) => {
            match $step.await {
                Ok(()) => row.state = $next.into(),
                Err(Failure::Later(error)) => {
                    tracing::warn!(%error, split = %row.id, "series split waits");
                    return Ok(Settled::Pending);
                }
                Err(Failure::Refused(key)) => {
                    row.state = REVERTING.into();
                    row.error_key = Some(key.into());
                }
            }
        };
    }
    loop {
        match row.state.as_str() {
            PLANNED => match attempt!(remote.original()) {
                Original::Intact => write!(remote.create(), CREATED),
                Original::Changed | Original::Cut | Original::Gone => {
                    row.state = REVERTING.into();
                    row.error_key = Some(remote.changed_key().into());
                }
            },
            CREATED => match attempt!(remote.original()) {
                Original::Cut => row.state = TRUNCATED.into(),
                // Deleted elsewhere: whatever the new series holds stays.
                Original::Gone => return Ok(Settled::Done),
                Original::Changed => {
                    row.state = REVERTING.into();
                    row.error_key = Some(remote.changed_key().into());
                }
                Original::Intact => {
                    if creates && !attempt!(remote.created()) {
                        return Ok(Settled::Reverted(remote.changed_key()));
                    }
                    attempt!(remote.before_cut());
                    store(repository, row, remote).await?;
                    write!(remote.cut(), TRUNCATED);
                }
            },
            TRUNCATED => match remote.finish().await {
                Err(Failure::Later(error)) => {
                    tracing::warn!(%error, split = %row.id, "series split waits");
                    return Ok(Settled::Pending);
                }
                Ok(()) => return Ok(Settled::Done),
                Err(Failure::Refused(key)) => {
                    tracing::warn!(key, split = %row.id, "series split left exceptions behind");
                    return Ok(Settled::Done);
                }
            },
            REVERTING => {
                let key = static_key(row.error_key.as_deref());
                match attempt!(remote.original()) {
                    // The cut landed after all (a lost answer): keep both halves.
                    Original::Cut => {
                        if creates && !attempt!(remote.created()) {
                            return Ok(Settled::Reverted(key));
                        }
                        row.state = TRUNCATED.into();
                    }
                    // The new series may be the only copy left.
                    Original::Gone => return Ok(Settled::Reverted(key)),
                    Original::Intact | Original::Changed => {
                        if creates {
                            attempt!(remote.discard());
                        }
                        return Ok(Settled::Reverted(key));
                    }
                }
            }
            _ => return Ok(Settled::Done),
        }
        store(repository, row, remote).await?;
    }
}

async fn store(
    repository: &SeriesSplitRepository<'_>,
    row: &mut SeriesSplitRow,
    remote: &Remote,
) -> Result<(), CalendarError> {
    row.plan_json = serde_json::to_string(&remote.plan()).map_err(unreadable)?;
    repository.save(row).await
}

fn unreadable(error: serde_json::Error) -> CalendarError {
    CalendarError::Persistence(sqlx::Error::Protocol(error.to_string()))
}

fn backoff(attempts: i64) -> Duration {
    Duration::seconds((60_i64 << attempts.clamp(0, 6)).min(3600))
}

/// Take one journalled split as far as it goes. The caller holds [`RUNNING`].
async fn advance(pool: &SqlitePool, mut row: SeriesSplitRow) -> Result<Settled, CalendarError> {
    let repository = SeriesSplitRepository::new(pool);
    let plan: SplitPlan = serde_json::from_str(&row.plan_json).map_err(unreadable)?;
    let creates = plan.creates();
    let mut remote = match Remote::connect(pool, &row.account_id, plan).await {
        Ok(remote) => remote,
        Err(failure) => {
            tracing::warn!(?failure, split = %row.id, "series split cannot connect");
            repository
                .postpone(&row.id, Utc::now() + backoff(row.attempts))
                .await?;
            return Ok(Settled::Pending);
        }
    };
    let settled = drive(&repository, &mut row, &mut remote, creates).await?;
    match settled {
        Settled::Done => repository.delete(&row.id).await?,
        Settled::Reverted(key) => {
            row.state = REVERTED.into();
            row.error_key = Some(key.into());
            repository.save(&row).await?;
        }
        Settled::Pending => {
            repository
                .postpone(&row.id, Utc::now() + backoff(row.attempts))
                .await?;
        }
    }
    if settled != Settled::Pending {
        remote.refresh_mirror(pool, &row.account_id).await;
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
        id: uuid::Uuid::new_v4().to_string(),
        account_id: event.account_id.clone(),
        provider: plan.provider().into(),
        series_uid: event.uid.clone(),
        next_uid,
        title: event.title.clone(),
        state: if plan.creates() { PLANNED } else { CREATED }.into(),
        plan_json: serde_json::to_string(&plan).map_err(unreadable)?,
        error_key: None,
        attempts: 0,
    };
    let _running = RUNNING.lock().await;
    let repository = SeriesSplitRepository::new(pool);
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
    }
}

/// A pending split owns its series: settle it before anything else writes there.
pub(super) async fn settle_before_write(
    pool: &SqlitePool,
    event: &CalendarEventRecord,
) -> Result<(), SaveError> {
    if event.source == "local" {
        return Ok(());
    }
    let repository = SeriesSplitRepository::new(pool);
    let rows = repository.open(&event.account_id, &event.source).await?;
    let touched = rows.into_iter().find(|row| {
        row.series_uid == event.uid
            || row.next_uid.as_deref() == Some(event.uid.as_str())
            // Graph names every occurrence and the new series anew.
            || (event.source == "outlook" && event.recurrence_instance >= 1)
    });
    let Some(touched) = touched else {
        return Ok(());
    };
    let _running = RUNNING.lock().await;
    if let Some(row) = repository.get(&touched.id).await? {
        if advance(pool, row).await? == Settled::Pending {
            return Err(SaveError::Validation(PENDING));
        }
    }
    // The event being edited was read before the split settled.
    Err(CalendarError::EventChanged.into())
}

/// Resume every split that is due. Returns how many were settled.
pub async fn resume_pending(pool: &SqlitePool, now: DateTime<Utc>) -> Result<usize, CalendarError> {
    let repository = SeriesSplitRepository::new(pool);
    let mut settled = 0;
    for id in repository.due(now).await? {
        let _running = RUNNING.lock().await;
        let Some(row) = repository.get(&id).await? else {
            continue;
        };
        if row.state == REVERTED {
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

#[cfg(test)]
mod tests;
