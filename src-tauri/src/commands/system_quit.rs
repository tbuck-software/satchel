//! What a macOS logout, restart or shutdown waits for before Satchel leaves.
//! The AppKit side is `utils::mac_terminate`.

use std::{
    collections::BTreeSet,
    future::Future,
    time::{Duration, Instant},
};

use tokio::time::timeout;

use crate::sync::idle::QUIT_LOGOUT_BUDGET;

/// Everything together. macOS reports an app that stalls a logout.
pub const BUDGET: Duration = Duration::from_secs(4);
/// A shutdown asked for again this soon after a refusal goes through.
const REFUSAL_COOLDOWN: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Leave,
    /// Refuse the shutdown: this window cannot save its draft.
    Stay(String),
}

/// One unsaveable draft must not block every later shutdown.
pub fn may_refuse(last_refusal: Option<Instant>, now: Instant) -> bool {
    last_refusal.is_none_or(|last| now.saturating_duration_since(last) >= REFUSAL_COOLDOWN)
}

/// The composers' answers to one flush.
pub struct Acks {
    id: String,
    pending: BTreeSet<String>,
    failed: Option<String>,
}

impl Acks {
    pub fn new(id: String, windows: BTreeSet<String>) -> Self {
        Self {
            id,
            pending: windows,
            failed: None,
        }
    }

    /// Ignores other rounds and windows that were not asked.
    pub fn acknowledge(&mut self, id: &str, caller: &str, saved: bool) {
        if id == self.id && self.pending.remove(caller) && !saved {
            self.failed.get_or_insert_with(|| caller.into());
        }
    }

    pub fn complete(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

pub trait Steps {
    /// Ask every composer to save, and wait until all have answered.
    fn flush(&self) -> impl Future<Output = ()> + Send;
    /// A window that answered the latest flush with "cannot save".
    fn unsaved(&self) -> Option<String>;
    /// Log IDLE out and let a running update install finish.
    fn wind_down(&self) -> impl Future<Output = ()> + Send;
}

/// The Cmd-Q preparation without its dialog, and never longer than `budget`.
pub async fn prepare(steps: &(impl Steps + Sync), may_refuse: bool, budget: Duration) -> Verdict {
    let refusal = || steps.unsaved().filter(|_| may_refuse).map(Verdict::Stay);
    let run = async {
        // A composer that never answers must not eat the logout's share.
        let share = budget.saturating_sub(QUIT_LOGOUT_BUDGET);
        let answered = timeout(share, steps.flush()).await.is_ok();
        if let Some(stay) = refusal() {
            return stay;
        }
        steps.wind_down().await;
        // The composers took edits during the wait: look once more.
        if answered {
            steps.flush().await;
        }
        refusal().unwrap_or(Verdict::Leave)
    };
    let verdict = timeout(budget, run).await;
    // A window may have failed while another one stalled past the budget.
    verdict.unwrap_or_else(|_| refusal().unwrap_or(Verdict::Leave))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// What one flush does: how long it takes (`None` hangs) and who fails.
    type Flush = (Option<Duration>, Option<&'static str>);

    #[derive(Default)]
    struct Fake {
        flushes: Mutex<Vec<Flush>>,
        unsaved: Mutex<Option<&'static str>>,
        log: Mutex<Vec<&'static str>>,
        wind_down: Duration,
    }

    impl Fake {
        fn new(flushes: &[Flush]) -> Self {
            Self {
                flushes: Mutex::new(flushes.to_vec()),
                ..Self::default()
            }
        }

        fn log(&self) -> Vec<&'static str> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Steps for Fake {
        async fn flush(&self) {
            self.log.lock().unwrap().push("flush");
            let (takes, failed) = self.flushes.lock().unwrap().remove(0);
            *self.unsaved.lock().unwrap() = failed;
            match takes {
                Some(takes) => tokio::time::sleep(takes).await,
                None => std::future::pending().await,
            }
        }

        fn unsaved(&self) -> Option<String> {
            self.unsaved.lock().unwrap().map(Into::into)
        }

        async fn wind_down(&self) {
            self.log.lock().unwrap().push("wind_down");
            tokio::time::sleep(self.wind_down).await;
        }
    }

    const QUICK: Flush = (Some(Duration::from_millis(50)), None);
    const STUCK: Flush = (None, None);
    const FAILS: Flush = (Some(Duration::from_millis(50)), Some("compose-1"));

    async fn run(fake: &Fake, may_refuse: bool) -> (Verdict, Duration) {
        let started = tokio::time::Instant::now();
        let verdict = prepare(fake, may_refuse, BUDGET).await;
        (verdict, started.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn saved_drafts_are_checked_again_after_the_logout() {
        let fake = Fake::new(&[QUICK, QUICK]);
        assert_eq!(run(&fake, true).await.0, Verdict::Leave);
        assert_eq!(fake.log(), ["flush", "wind_down", "flush"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_composer_cannot_hold_the_shutdown() {
        let fake = Fake::new(&[STUCK]);
        let (verdict, took) = run(&fake, true).await;
        assert_eq!(verdict, Verdict::Leave);
        assert!(took <= BUDGET, "{took:?}");
        // The logout still had its turn.
        assert_eq!(fake.log(), ["flush", "wind_down"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_logout_or_second_look_cannot_hold_the_shutdown() {
        let mut logout = Fake::new(&[QUICK, QUICK]);
        logout.wind_down = Duration::from_secs(600);
        for fake in [logout, Fake::new(&[QUICK, STUCK])] {
            let (verdict, took) = run(&fake, true).await;
            assert_eq!(verdict, Verdict::Leave);
            assert!(took >= BUDGET && took < BUDGET + Duration::from_millis(10));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_draft_that_cannot_be_saved_refuses_the_shutdown() {
        let fake = Fake::new(&[FAILS]);
        assert_eq!(run(&fake, true).await.0, Verdict::Stay("compose-1".into()));
        assert_eq!(fake.log(), ["flush"]);

        let later = Fake::new(&[QUICK, FAILS]);
        assert_eq!(run(&later, true).await.0, Verdict::Stay("compose-1".into()));

        // Known although another window never answers.
        let partial = Fake::new(&[(None, Some("compose-1"))]);
        assert_eq!(
            run(&partial, true).await.0,
            Verdict::Stay("compose-1".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_repeated_shutdown_goes_through_with_an_unsaved_draft() {
        let fake = Fake::new(&[FAILS, FAILS]);
        assert_eq!(run(&fake, false).await.0, Verdict::Leave);
        assert_eq!(fake.log(), ["flush", "wind_down", "flush"]);

        let now = Instant::now();
        assert!(may_refuse(None, now));
        assert!(!may_refuse(Some(now), now + Duration::from_secs(30)));
        assert!(may_refuse(Some(now), now + REFUSAL_COOLDOWN));
    }

    #[test]
    fn only_asked_windows_answer_their_own_round() {
        let mut acks = Acks::new(
            "now".into(),
            BTreeSet::from(["main".into(), "compose-1".into()]),
        );
        acks.acknowledge("before", "main", false);
        acks.acknowledge("now", "tray-popover", false);
        assert!(!acks.complete());
        assert_eq!(acks.failed(), None);
        acks.acknowledge("now", "compose-1", false);
        acks.acknowledge("now", "main", true);
        // A second answer does not change the first.
        acks.acknowledge("now", "main", false);
        assert!(acks.complete());
        assert_eq!(acks.failed(), Some("compose-1"));
    }
}
