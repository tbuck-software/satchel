//! What a macOS logout, restart or shutdown waits for before Satchel leaves.
//! It is never refused. The AppKit side is `utils::mac_terminate`.

use std::{
    collections::BTreeSet,
    future::Future,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::Duration,
};

use tokio::time::timeout;

use crate::sync::idle::QUIT_LOGOUT_BUDGET;

/// Everything together. macOS reports an app that stalls a logout.
pub const BUDGET: Duration = Duration::from_secs(4);
/// Kept for the second look, whatever the first save and the logout take.
const RECHECK_BUDGET: Duration = Duration::from_secs(1);

/// The reasons AERegistry.h lists for `kAEQuitReason`; anything else is interactive.
pub fn is_system_quit_reason(code: u32) -> bool {
    // Quit all, shut down, restart, really log out.
    matches!(&code.to_be_bytes(), b"quia" | b"shut" | b"rest" | b"rlgo")
}

/// `userCanceledErr`: the answer to a quit event Satchel refuses.
pub const QUIT_REFUSED: i32 = -128;

/// What a quit Apple Event starts.
#[derive(Debug, PartialEq, Eq)]
pub enum QuitEvent {
    /// A logout or shutdown: the bounded preparation, never refused.
    Prepare,
    /// A shutdown is already being prepared; answered with it.
    Join,
    /// Dock, App Switcher, AppleScript: the Cmd-Q path, which may be refused.
    Interactive,
}

/// `reason` is the event's `kAEQuitReason`, when it has one.
pub fn quit_event(reason: Option<u32>, shutting_down: bool) -> QuitEvent {
    match (shutting_down, reason.is_some_and(is_system_quit_reason)) {
        (true, _) => QuitEvent::Join,
        (false, true) => QuitEvent::Prepare,
        (false, false) => QuitEvent::Interactive,
    }
}

/// Quit events whose answer waits for the outcome.
pub struct Held<T>(Vec<T>);

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Held<T> {
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn hold(&mut self, event: T) {
        self.0.push(event);
    }

    /// The events to answer now, and the error to answer them with. A refusal
    /// during a shutdown answers nothing: the system is never refused.
    pub fn settle(&mut self, quits: bool, shutting_down: bool) -> (Vec<T>, Option<i32>) {
        if !quits && shutting_down {
            return (Vec::new(), None);
        }
        (
            std::mem::take(&mut self.0),
            (!quits).then_some(QUIT_REFUSED),
        )
    }
}

/// A system shutdown is final: one preparation, one reply.
#[derive(Default)]
pub struct Shutdown {
    started: AtomicBool,
    replied: AtomicBool,
}

impl Shutdown {
    pub const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            replied: AtomicBool::new(false),
        }
    }

    /// `false` when one is already under way.
    pub fn begin(&self) -> bool {
        !self.started.swap(true, SeqCst)
    }

    pub fn started(&self) -> bool {
        self.started.load(SeqCst)
    }

    pub fn replied(&self) -> bool {
        self.replied.load(SeqCst)
    }

    /// `true` for exactly one of the preparation and the backstop.
    pub fn claim_reply(&self) -> bool {
        self.started() && !self.replied.swap(true, SeqCst)
    }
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
    /// Log IDLE out.
    fn log_out(&self) -> impl Future<Output = ()> + Send;
    /// Wait for an update that is replacing the bundle.
    fn finish_install(&self) -> impl Future<Output = ()> + Send;
}

/// Save drafts, log out and save again, for at most `budget`. Returns a window
/// that reported it cannot save, for the log; the shutdown goes on regardless.
pub async fn prepare(steps: &(impl Steps + Sync), budget: Duration) -> Option<String> {
    let mut unsaved = None;
    let run = async {
        let first = budget.saturating_sub(QUIT_LOGOUT_BUDGET + RECHECK_BUDGET);
        let _ = timeout(first, steps.flush()).await;
        unsaved = steps.unsaved();
        let _ = timeout(QUIT_LOGOUT_BUDGET, steps.log_out()).await;
        // Edits came in meanwhile. Ask again even if one window never answers.
        steps.flush().await;
        steps.finish_install().await;
    };
    let _ = timeout(budget, run).await;
    unsaved.or_else(|| steps.unsaved())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::time::Instant;

    use super::*;

    /// What one flush does: how long it takes (`None` hangs) and who fails.
    type Flush = (Option<Duration>, Option<&'static str>);

    #[derive(Default)]
    struct Fake {
        flushes: Mutex<Vec<Flush>>,
        unsaved: Mutex<Option<&'static str>>,
        log: Mutex<Vec<(&'static str, Instant)>>,
        log_out: Duration,
        install: Duration,
    }

    impl Fake {
        fn new(flushes: &[Flush]) -> Self {
            Self {
                flushes: Mutex::new(flushes.to_vec()),
                ..Self::default()
            }
        }

        fn record(&self, step: &'static str) {
            self.log.lock().unwrap().push((step, Instant::now()));
        }

        fn steps(&self) -> Vec<&'static str> {
            self.log.lock().unwrap().iter().map(|(s, _)| *s).collect()
        }
    }

    impl Steps for Fake {
        async fn flush(&self) {
            self.record("flush");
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

        async fn log_out(&self) {
            self.record("log_out");
            tokio::time::sleep(self.log_out).await;
        }

        async fn finish_install(&self) {
            tokio::time::sleep(self.install).await;
            self.record("installed");
        }
    }

    const QUICK: Flush = (Some(Duration::from_millis(50)), None);
    const STUCK: Flush = (None, None);
    const FAILS: Flush = (Some(Duration::from_millis(50)), Some("compose-1"));

    async fn run(fake: &Fake) -> (Option<String>, Duration) {
        let started = Instant::now();
        let unsaved = prepare(fake, BUDGET).await;
        (unsaved, started.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn saved_drafts_are_checked_again_after_the_logout() {
        let fake = Fake::new(&[QUICK, QUICK]);
        let (unsaved, took) = run(&fake).await;
        assert_eq!(unsaved, None);
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert_eq!(fake.steps(), ["flush", "log_out", "flush", "installed"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_composer_does_not_cost_the_others_their_second_save() {
        let fake = Fake::new(&[STUCK, STUCK]);
        let (_, took) = run(&fake).await;
        assert!(took <= BUDGET + Duration::from_millis(10), "{took:?}");
        assert_eq!(fake.steps(), ["flush", "log_out", "flush"]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_second_save_keeps_its_time_when_everything_before_it_stalls() {
        let mut fake = Fake::new(&[STUCK, STUCK]);
        fake.log_out = Duration::from_secs(600);
        let started = Instant::now();
        let (_, took) = run(&fake).await;
        assert!(took <= BUDGET + Duration::from_millis(10), "{took:?}");
        let second = fake.log.lock().unwrap()[2];
        assert_eq!(second.0, "flush");
        assert!(second.1 - started <= BUDGET - RECHECK_BUDGET);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_save_is_reported_even_if_the_second_look_is_clean_or_stalls() {
        for flushes in [[FAILS, QUICK], [FAILS, STUCK], [QUICK, FAILS]] {
            let fake = Fake::new(&flushes);
            assert_eq!(run(&fake).await.0.as_deref(), Some("compose-1"));
        }
        // Known although another window never answers.
        let partial = Fake::new(&[(None, Some("compose-1")), STUCK]);
        assert_eq!(run(&partial).await.0.as_deref(), Some("compose-1"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_install_is_waited_for_within_the_budget() {
        let mut quick = Fake::new(&[QUICK, QUICK]);
        quick.install = Duration::from_secs(2);
        assert!(run(&quick).await.1 >= quick.install);
        assert_eq!(quick.steps().last(), Some(&"installed"));

        let mut stuck = Fake::new(&[QUICK, QUICK]);
        stuck.install = Duration::from_secs(600);
        let took = run(&stuck).await.1;
        assert!(took <= BUDGET + Duration::from_millis(10), "{took:?}");
    }

    #[test]
    fn only_documented_reasons_make_a_quit_the_systems() {
        let code = |s: &[u8; 4]| u32::from_be_bytes(*s);
        for reason in [b"quia", b"shut", b"rest", b"rlgo"] {
            assert!(is_system_quit_reason(code(reason)));
        }
        // `logo`, `rrst` and `rsdn` name events that only open a dialog.
        for other in [b"logo", b"rrst", b"rsdn", b"quit", b"why?", b"abcd"] {
            assert!(!is_system_quit_reason(code(other)));
        }
        assert!(!is_system_quit_reason(0));
    }

    #[test]
    fn a_quit_event_is_prepared_joined_or_treated_like_cmd_q() {
        let code = |s: &[u8; 4]| Some(u32::from_be_bytes(*s));
        for reason in [code(b"quia"), code(b"shut"), code(b"rest"), code(b"rlgo")] {
            assert_eq!(quit_event(reason, false), QuitEvent::Prepare);
        }
        for reason in [None, code(b"logo"), Some(0)] {
            assert_eq!(quit_event(reason, false), QuitEvent::Interactive);
        }
        assert_eq!(quit_event(None, true), QuitEvent::Join);
        assert_eq!(quit_event(code(b"rlgo"), true), QuitEvent::Join);
    }

    #[test]
    fn a_held_quit_event_is_answered_once_and_truthfully() {
        let mut held = Held::new();
        held.hold(1);
        held.hold(2);
        assert_eq!(held.settle(false, false), (vec![1, 2], Some(QUIT_REFUSED)));
        assert_eq!(held.settle(true, false), (vec![], None));

        held.hold(3);
        // A save that fails during a shutdown refuses nothing.
        assert_eq!(held.settle(false, true), (vec![], None));
        assert_eq!(held.settle(true, true), (vec![3], None));
    }

    #[test]
    fn a_shutdown_is_prepared_once_and_answered_once() {
        let shutdown = Shutdown::new();
        assert!(!shutdown.claim_reply(), "nothing to answer yet");
        assert!(shutdown.begin());
        // A second terminate request while the first is pending.
        assert!(!shutdown.begin());
        assert!(shutdown.started() && !shutdown.replied());
        // The preparation and the backstop race: one of them replies.
        let replies = std::thread::scope(|scope| {
            let racers: Vec<_> = (0..2)
                .map(|_| scope.spawn(|| shutdown.claim_reply()))
                .collect();
            racers
                .into_iter()
                .filter_map(|r| r.join().unwrap().then_some(()))
                .count()
        });
        assert_eq!(replies, 1);
        assert!(shutdown.replied() && !shutdown.claim_reply());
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
