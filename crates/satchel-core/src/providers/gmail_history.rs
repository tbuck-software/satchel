//! One run's slice of a Gmail `history.list` feed.
//!
//! A run may only spend so many message GETs. The slice therefore ends at a
//! record boundary, and the cursor moves to the last record it holds. A record
//! that alone exceeds the budget is taken in pieces and remembered as a
//! `HistoryPartial`; the cursor never moves past it before it is done.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Where a record too large for one run was left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HistoryPartial {
    pub record_id: String,
    /// Touched messages of that record already handled, in id order.
    pub done: usize,
}

/// How a touched message must be refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refresh {
    /// Newly added, or a label change that can move it between folders.
    Full,
    /// Only UNREAD/STARRED changed: labels alone settle it.
    FlagsOnly,
}

/// One history record, reduced to what the slice needs.
#[derive(Debug, Default)]
pub(super) struct RecordView {
    pub id: Option<String>,
    pub deleted: Vec<String>,
    /// Touched messages in record order, possibly repeated.
    pub touched: Vec<(String, Refresh)>,
}

#[derive(Debug)]
struct Mark {
    record_id: String,
    /// `ids.len()` once this record was added.
    ids_after: usize,
    /// `removals.len()` once this record was added.
    removals_after: usize,
}

#[derive(Debug, Default)]
pub(super) struct HistorySlice {
    pub ids: Vec<String>,
    pub refresh: HashMap<String, Refresh>,
    pub removals: Vec<String>,
    /// Set when the budget ended the slice inside a record.
    pub partial: Option<HistoryPartial>,
    /// The budget ended the slice before the feed did.
    pub budget_reached: bool,
    marks: Vec<Mark>,
}

impl HistorySlice {
    /// Add `record` unless the budget forbids it. `false` ends the slice.
    pub fn add(
        &mut self,
        record: RecordView,
        resume: Option<&HistoryPartial>,
        budget: usize,
    ) -> bool {
        let skip = match (resume, record.id.as_ref()) {
            (Some(partial), Some(id)) if &partial.record_id == id => partial.done,
            _ => 0,
        };
        // Within the record: a Full touch wins.
        let mut ordered: Vec<(String, Refresh)> = Vec::new();
        for (id, refresh) in record.touched {
            match ordered.iter_mut().find(|(seen, _)| *seen == id) {
                Some(existing) => {
                    if refresh == Refresh::Full {
                        existing.1 = Refresh::Full;
                    }
                }
                None => ordered.push((id, refresh)),
            }
        }
        // Gmail does not promise an order inside a record; the offset of a
        // resumed record must count the same messages on every read.
        ordered.sort_by(|a, b| a.0.cmp(&b.0));
        let entries = ordered.into_iter().skip(skip).collect::<Vec<_>>();
        let fresh = entries
            .iter()
            .filter(|(id, _)| !self.refresh.contains_key(id))
            .count();
        // Without an id the cursor could not say where it stopped.
        let tracked = record.id.is_some();
        if tracked && self.ids.len() + fresh > budget {
            self.budget_reached = true;
            if self.ids.is_empty() && !entries.is_empty() {
                let record_id = record.id.clone().unwrap_or_default();
                self.removals.extend(record.deleted);
                for (id, refresh) in entries.into_iter().take(budget.max(1)) {
                    self.touch(id, refresh);
                }
                self.partial = Some(HistoryPartial {
                    record_id,
                    done: skip + self.ids.len(),
                });
            }
            return false;
        }
        self.removals.extend(record.deleted);
        for (id, refresh) in entries {
            self.touch(id, refresh);
        }
        if let Some(record_id) = record.id {
            self.marks.push(Mark {
                record_id,
                ids_after: self.ids.len(),
                removals_after: self.removals.len(),
            });
        }
        true
    }

    fn touch(&mut self, id: String, refresh: Refresh) {
        match self.refresh.get_mut(&id) {
            Some(existing) => {
                if refresh == Refresh::Full {
                    *existing = Refresh::Full;
                }
            }
            None => {
                self.refresh.insert(id.clone(), refresh);
                self.ids.push(id);
            }
        }
    }

    /// The last record whose messages are all within the first `fetched` ids,
    /// and how many removals belong to the records up to it.
    pub fn completed_through(&self, fetched: usize) -> (Option<&str>, usize) {
        self.marks
            .iter()
            .rev()
            .find(|mark| mark.ids_after <= fetched)
            .map_or((None, 0), |mark| {
                (Some(mark.record_id.as_str()), mark.removals_after)
            })
    }
}

/// Labels whose change never alters which folder holds a message: read and
/// star state, and Gmail's own views, which are not places a message lives.
pub(super) fn is_flag_label(label: &str) -> bool {
    matches!(label, "UNREAD" | "STARRED" | "IMPORTANT" | "CHAT") || label.starts_with("CATEGORY_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, touched: &[(&str, Refresh)]) -> RecordView {
        RecordView {
            id: Some(id.into()),
            deleted: vec![],
            touched: touched.iter().map(|(m, r)| ((*m).into(), *r)).collect(),
        }
    }

    #[test]
    fn a_slice_ends_before_the_record_that_would_exceed_the_budget() {
        let mut slice = HistorySlice::default();
        assert!(slice.add(
            record("10", &[("a", Refresh::Full), ("b", Refresh::Full)]),
            None,
            3
        ));
        // "a" repeats, so this record adds one message and fits.
        assert!(slice.add(
            record("20", &[("a", Refresh::Full), ("c", Refresh::Full)]),
            None,
            3
        ));
        assert!(!slice.add(record("30", &[("d", Refresh::Full)]), None, 3));
        assert_eq!(slice.ids, ["a", "b", "c"]);
        assert!(slice.budget_reached && slice.partial.is_none());
        assert_eq!(slice.completed_through(3).0, Some("20"));
        assert_eq!(slice.completed_through(2).0, Some("10"));
        assert_eq!(slice.completed_through(1).0, None);
    }

    #[test]
    fn an_oversized_first_record_is_taken_in_pieces_and_resumed() {
        let touched: Vec<_> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| (*id, Refresh::Full))
            .collect();
        let mut first = HistorySlice::default();
        assert!(!first.add(record("10", &touched), None, 2));
        assert_eq!(first.ids, ["a", "b"]);
        let partial = first.partial.clone().expect("remembered");
        assert_eq!(
            partial,
            HistoryPartial {
                record_id: "10".into(),
                done: 2
            }
        );
        // The record is not complete: the cursor may not pass it.
        assert_eq!(first.completed_through(2).0, None);

        let mut second = HistorySlice::default();
        assert!(!second.add(record("10", &touched), Some(&partial), 2));
        assert_eq!(second.ids, ["c", "d"]);
        let partial = second.partial.clone().expect("remembered");
        assert_eq!(partial.done, 4);

        let mut third = HistorySlice::default();
        assert!(third.add(record("10", &touched), Some(&partial), 2));
        assert_eq!(third.ids, ["e"]);
        assert!(third.partial.is_none());
        assert_eq!(third.completed_through(1).0, Some("10"));
    }

    #[test]
    fn a_full_touch_beats_a_flag_only_touch_of_the_same_message() {
        let mut slice = HistorySlice::default();
        slice.add(record("10", &[("a", Refresh::FlagsOnly)]), None, 5);
        slice.add(record("20", &[("a", Refresh::Full)]), None, 5);
        assert_eq!(slice.refresh["a"], Refresh::Full);
        assert_eq!(slice.ids, ["a"]);
    }
}
