//! A split on CalDAV: the new resource is created with `If-None-Match: *` under
//! a UID chosen here, the original replaced with `If-Match` and marked.
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::times::rule_ends_before;
use super::{Continuation, Failure, Original, READ_ONLY, WRITE_FAILED};
use crate::calendar::{ics_series, SaveError};
use crate::db::accounts::{AccountRepository, CalendarAccountConnection};
use crate::db::calendar::{caldav_event_id, CalendarEventEditState, CalendarRepository};
use crate::providers::dav::{CalendarObjects, DavWriteError};

const CHANGED: &str = "backend.errors.calendarEventChanged";
const UNAVAILABLE: &str = "backend.errors.calendarRemoteUnavailable";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub row_id: String,
    pub href: String,
    pub collection: String,
    /// Operation id, written onto the original with the cut.
    pub op: String,
    /// The original's ETag when the split was planned.
    pub version: String,
    /// The original's start and rule then.
    pub shape: Option<String>,
    pub uid: String,
    /// First date, as the original's RRULE counts, that leaves it.
    pub boundary: chrono::DateTime<chrono::Utc>,
    /// The original once cut.
    pub ended: String,
    pub next: Option<Next>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Next {
    pub row_id: String,
    pub href: String,
    pub uid: String,
    pub ics: String,
    /// The ETag of the resource as this operation wrote it.
    #[serde(default)]
    pub owned: Option<String>,
}

impl Plan {
    /// `next` is `(UID, resource)` of the new series, `None` to delete.
    pub(crate) fn new(
        account: &CalendarAccountConnection,
        existing: &CalendarEventEditState,
        raw: &str,
        ended: String,
        next: Option<(String, String)>,
    ) -> Result<Self, SaveError> {
        let unavailable = || SaveError::Validation(UNAVAILABLE);
        let present = |value: &Option<String>| {
            value
                .clone()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(unavailable)
        };
        let objects = CalendarObjects::connect(&account.config)
            .map_err(SaveError::Remote)?
            .ok_or_else(unavailable)?;
        let href = present(&existing.remote_href)?;
        let collection = present(&existing.event.collection_href)?;
        let next = next
            .map(|(uid, ics)| {
                // Without the domain: servers disagree on how to encode `@`.
                let name = uid.split('@').next().unwrap_or(&uid);
                let href = objects
                    .href_in(&collection, name)
                    .map_err(|error| SaveError::Remote(error.to_string()))?;
                Ok::<_, SaveError>(Next {
                    row_id: caldav_event_id(&account.id, &href),
                    href,
                    uid,
                    ics,
                    owned: None,
                })
            })
            .transpose()?;
        let uid = existing.event.uid.clone();
        // The cut rule's UNTIL says where the original now ends.
        let boundary = ics_series::until_of(&ended, &uid)?;
        let op = uuid::Uuid::new_v4().to_string();
        Ok(Self {
            row_id: existing.event.id.clone(),
            href,
            collection,
            version: present(&existing.remote_etag)?,
            shape: ics_series::shape(raw, &uid),
            ended: ics_series::marked(&ended, &uid, &op)?,
            op,
            uid,
            boundary,
            next,
        })
    }
}

/// Whether the resource still says what was sent: proof for an unanswered PUT.
fn same_content(ics: &str, next: &Next) -> bool {
    let sent = ics_series::content(&next.ics, &next.uid);
    sent.is_some() && ics_series::content(ics, &next.uid) == sent
}

fn holds(ics: &str, uid: &str) -> bool {
    ics_series::Resource::parse(ics, uid).is_ok()
}

fn failure(error: DavWriteError) -> Failure {
    match error {
        DavWriteError::PreconditionFailed | DavWriteError::NotFound => Failure::Refused(CHANGED),
        DavWriteError::Forbidden => Failure::Refused(READ_ONLY),
        DavWriteError::Other(error) => {
            // 4xx other than "try again" repeats itself.
            let refused = [" 400", " 405", " 409", " 413", " 415", " 422"]
                .iter()
                .any(|status| error.contains(status));
            if refused {
                tracing::warn!(%error, "CalDAV refused a series split");
                Failure::Refused(WRITE_FAILED)
            } else {
                Failure::Later(error)
            }
        }
    }
}

pub(crate) struct Remote {
    objects: CalendarObjects,
    pub plan: Plan,
}

impl Remote {
    pub async fn connect(pool: &SqlitePool, account_id: &str, plan: Plan) -> Result<Self, Failure> {
        let account = AccountRepository::new(pool)
            .calendar_connection(account_id)
            .await
            .map_err(|error| Failure::Later(error.to_string()))?;
        let objects = CalendarObjects::connect(&account.config)
            .map_err(Failure::Later)?
            .ok_or_else(|| Failure::Later("CalDAV is not configured".into()))?;
        Ok(Self { objects, plan })
    }

    async fn get(&self, href: &str) -> Result<Option<(String, Option<String>)>, Failure> {
        self.objects.get(href).await.map_err(failure)
    }

    pub async fn original(&mut self) -> Result<Original, Failure> {
        let Some((ics, etag)) = self.get(&self.plan.href).await? else {
            return Ok(Original::Gone);
        };
        let uid = &self.plan.uid;
        let cut = ics_series::Resource::parse(&ics, uid)
            .ok()
            .and_then(|resource| resource.rrule())
            .is_some_and(|rule| rule_ends_before(&rule, self.plan.boundary));
        Ok(if cut {
            let as_planned = ics_series::until_of(&ics, uid).ok() == Some(self.plan.boundary);
            let ours = ics_series::split_mark(&ics, uid).as_deref() == Some(self.plan.op.as_str());
            if ours && as_planned {
                Original::Cut
            } else {
                Original::CutElsewhere
            }
        } else if !self.plan.version.is_empty()
            && etag.as_deref() == Some(self.plan.version.as_str())
        {
            Original::Intact
        } else {
            // A different or missing version: only an unchanged start and rule
            // show that the original still covers the tail.
            Original::Changed {
                covers: ics_series::shape(&ics, uid) == self.plan.shape,
            }
        })
    }

    pub async fn continuation(&mut self) -> Result<Continuation, Failure> {
        let Some(next) = &self.plan.next else {
            return Ok(Continuation::Absent);
        };
        Ok(match self.get(&next.href).await? {
            None => Continuation::Absent,
            // Somebody else's resource under our name is left alone.
            Some((ics, _)) if !holds(&ics, &next.uid) => Continuation::Absent,
            Some((_, Some(etag))) if next.owned.as_ref() == Some(&etag) => Continuation::Ours,
            Some(_) => Continuation::Changed,
        })
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let named = match self.objects.create(&next.href, &next.ics).await {
            Ok(etag) => etag,
            // Taken: ours only if it holds the UID chosen for it, as written.
            Err(DavWriteError::PreconditionFailed) => None,
            Err(error) => return Err(failure(error)),
        };
        let owned = match named {
            Some(etag) => etag,
            None => match self.get(&next.href).await? {
                Some((ics, Some(etag))) if holds(&ics, &next.uid) => {
                    let unchanged = match &next.owned {
                        Some(owned) => *owned == etag,
                        None => same_content(&ics, &next),
                    };
                    if !unchanged {
                        return Err(Failure::Unproven("the new series was changed"));
                    }
                    etag
                }
                Some((ics, _)) if holds(&ics, &next.uid) => {
                    return Err(Failure::Unproven("the server names no version"))
                }
                _ => return Err(Failure::Refused(WRITE_FAILED)),
            },
        };
        if let Some(next) = self.plan.next.as_mut() {
            next.owned = Some(owned);
        }
        Ok(())
    }

    pub async fn cut(&mut self) -> Result<(), Failure> {
        self.objects
            .replace(&self.plan.href, &self.plan.ended, &self.plan.version)
            .await
            .map_err(failure)
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        match self.continuation().await? {
            Continuation::Absent => return Ok(()),
            Continuation::Changed => return Err(Failure::Unproven("the new series was changed")),
            Continuation::Ours => {}
        }
        let Some((href, etag)) = self
            .plan
            .next
            .as_ref()
            .and_then(|next| Some((next.href.clone(), next.owned.clone()?)))
        else {
            return Ok(());
        };
        self.objects.delete(&href, &etag).await.map_err(failure)
    }

    async fn mirror(
        &self,
        pool: &SqlitePool,
        account_id: &str,
        row_id: &str,
        href: &str,
    ) -> Result<(), String> {
        let repository = CalendarRepository::new(pool);
        match self.objects.get(href).await.map_err(|e| e.to_string())? {
            Some((ics, etag)) => repository
                .upsert_caldav_resource(
                    row_id,
                    account_id,
                    &self.plan.collection,
                    href,
                    etag.as_deref(),
                    &ics,
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => {
                // Never mirrored is as good as removed.
                let _ = repository.delete_event(account_id, row_id).await;
                Ok(())
            }
        }
    }

    pub async fn refresh_mirror(&mut self, pool: &SqlitePool, account_id: &str) {
        let mut halves = vec![(self.plan.row_id.as_str(), self.plan.href.as_str())];
        if let Some(next) = &self.plan.next {
            halves.push((next.row_id.as_str(), next.href.as_str()));
        }
        for (row_id, href) in halves {
            if let Err(error) = self.mirror(pool, account_id, row_id, href).await {
                tracing::warn!(%error, account_id, "CalDAV mirror after a split failed");
            }
        }
    }
}
