//! A split on CalDAV: the new resource is created with `If-None-Match: *` under
//! a UID chosen here, the original replaced with `If-Match`.
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::times::rule_ends_before;
use super::{Failure, Original, READ_ONLY, WRITE_FAILED};
use crate::calendar::{ics_series, SaveError};
use crate::db::accounts::{AccountRepository, CalendarAccountConnection};
use crate::db::calendar::{CalendarEventEditState, CalendarRepository};
use crate::providers::dav::{CalendarObjects, DavWriteError};

const CHANGED: &str = "backend.errors.calendarEventChanged";
const UNAVAILABLE: &str = "backend.errors.calendarRemoteUnavailable";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub row_id: String,
    pub href: String,
    pub collection: String,
    /// The original's ETag when the split was planned.
    pub version: String,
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
}

impl Plan {
    /// `next` is `(row id, UID, resource)` of the new series, `None` to delete.
    pub(crate) fn new(
        account: &CalendarAccountConnection,
        existing: &CalendarEventEditState,
        ended: String,
        next: Option<(String, String, String)>,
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
            .map(|(row_id, uid, ics)| {
                let href = objects
                    .href_in(&collection, &uid)
                    .map_err(|error| SaveError::Remote(error.to_string()))?;
                Ok::<_, SaveError>(Next {
                    row_id,
                    href,
                    uid,
                    ics,
                })
            })
            .transpose()?;
        // The cut rule's UNTIL says where the original now ends.
        let boundary = ics_series::until_of(&ended, &existing.event.uid)?;
        Ok(Self {
            row_id: existing.event.id.clone(),
            href,
            collection,
            version: present(&existing.remote_etag)?,
            uid: existing.event.uid.clone(),
            boundary,
            ended,
            next,
        })
    }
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
        let cut = ics_series::Resource::parse(&ics, &self.plan.uid)
            .ok()
            .and_then(|resource| resource.rrule())
            .is_some_and(|rule| rule_ends_before(&rule, self.plan.boundary));
        Ok(if cut {
            Original::Cut
        } else if etag.is_none_or(|etag| etag == self.plan.version) {
            // Without an ETag here, `If-Match` on the cut still guards it.
            Original::Intact
        } else {
            Original::Changed
        })
    }

    pub async fn created(&mut self) -> Result<bool, Failure> {
        match &self.plan.next {
            Some(next) => Ok(self.get(&next.href).await?.is_some()),
            None => Ok(false),
        }
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = &self.plan.next else {
            return Ok(());
        };
        match self.objects.create(&next.href, &next.ics).await {
            Ok(()) => Ok(()),
            // Taken: ours only if it holds the UID chosen for it.
            Err(DavWriteError::PreconditionFailed) => {
                let ours = self
                    .get(&next.href)
                    .await?
                    .is_some_and(|(ics, _)| ics_series::Resource::parse(&ics, &next.uid).is_ok());
                if ours {
                    Ok(())
                } else {
                    Err(Failure::Refused(WRITE_FAILED))
                }
            }
            Err(error) => Err(failure(error)),
        }
    }

    pub async fn cut(&mut self) -> Result<(), Failure> {
        self.objects
            .replace(&self.plan.href, &self.plan.ended, &self.plan.version)
            .await
            .map_err(failure)
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        match &self.plan.next {
            Some(next) => self.objects.delete(&next.href).await.map_err(failure),
            None => Ok(()),
        }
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
