//! Quit waits for acknowledgements from the IPC callers in the current round.

#[tauri::command]
pub fn acknowledge_draft_flush(window: tauri::WebviewWindow, round_id: String, saved: bool) {
    #[cfg(desktop)]
    desktop::acknowledge(window, round_id, saved);
    #[cfg(mobile)]
    let _ = (window, round_id, saved);
}

#[cfg(target_os = "macos")]
pub(crate) use desktop::{abandon_round, composer_windows};
#[cfg(desktop)]
pub(crate) use desktop::{recheck_before_exit, request_exit};

#[cfg(desktop)]
mod desktop {
    use std::{collections::BTreeSet, sync::Mutex, time::Duration};

    use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
    use tauri_plugin_dialog::{
        DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
    };

    use crate::commands::{app_update, draft_editors, ui_strings};

    /// After one second, ask whether to give the composer more time.
    const DRAFT_FLUSH_GRACE: Duration = Duration::from_secs(1);

    #[derive(Debug, PartialEq, Eq)]
    enum Step {
        Wait,
        FlushAgain,
        Confirm(String),
        StayOpen(Option<String>),
        Exit,
        QuitAnyway,
    }

    #[derive(PartialEq, Eq)]
    enum Phase {
        Saving,
        Confirming,
        Waiting,
    }

    struct Round {
        id: String,
        pending: BTreeSet<String>,
        failed: Option<String>,
        phase: Phase,
    }

    impl Round {
        fn new(windows: BTreeSet<String>) -> Self {
            Self {
                id: uuid::Uuid::new_v4().to_string(),
                pending: windows,
                failed: None,
                phase: Phase::Saving,
            }
        }

        fn acknowledge(&mut self, caller: &str, saved: bool) -> Step {
            if !self.pending.remove(caller) {
                return Step::Wait;
            }
            if !saved && self.failed.is_none() {
                self.failed = Some(caller.into());
            }
            self.progress()
        }

        fn progress(&self) -> Step {
            if self.phase == Phase::Confirming || !self.pending.is_empty() {
                return Step::Wait;
            }
            match &self.failed {
                Some(window) => Step::StayOpen(Some(window.clone())),
                // Other windows could have been edited while we waited.
                None if self.phase == Phase::Waiting => Step::FlushAgain,
                None => Step::Exit,
            }
        }

        fn deadline(&mut self) -> Step {
            match self.pending.first() {
                Some(window) if self.phase != Phase::Confirming => {
                    self.phase = Phase::Confirming;
                    Step::Confirm(window.clone())
                }
                _ => Step::Wait,
            }
        }

        fn decide(&mut self, decision: Decision) -> Step {
            if self.phase != Phase::Confirming {
                return Step::Wait;
            }
            match decision {
                Decision::KeepWaiting => {
                    self.phase = Phase::Waiting;
                    self.progress()
                }
                Decision::Cancel => Step::StayOpen(self.failed.clone()),
                Decision::QuitAnyway => Step::QuitAnyway,
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Decision {
        KeepWaiting,
        Cancel,
        QuitAnyway,
    }

    impl Decision {
        /// The dialog's buttons in order. AppKit presses the first one when it
        /// ends the sheet to terminate, so that one must stay harmless.
        #[cfg(any(target_os = "macos", test))]
        fn from_button(index: isize) -> Self {
            match index {
                0 => Self::KeepWaiting,
                1 => Self::QuitAnyway,
                _ => Self::Cancel,
            }
        }
    }

    /// What a step does to the app.
    trait Host {
        fn flush_again(&self);
        fn confirm(&self, id: &str, window: &str);
        fn exit(&self);
        /// `false` when there is no update to install.
        fn install_on_exit(&self) -> bool;
        /// The quit is off and the app stays.
        fn hand_back(&self, window: Option<&str>);
    }

    fn perform(step: Step, id: &str, host: &impl Host) {
        match step {
            Step::Wait => {}
            Step::StayOpen(window) => host.hand_back(window.as_deref()),
            Step::FlushAgain => host.flush_again(),
            Step::Confirm(window) => host.confirm(id, &window),
            Step::Exit if host.install_on_exit() => {
                // The updater owns this exit. A failed install leaves Quit available.
                *QUIT.lock().expect("draft flush lock") = QuitState::Idle;
            }
            Step::Exit | Step::QuitAnyway => host.exit(),
        }
    }

    impl Host for AppHandle {
        fn flush_again(&self) {
            if !request_exit(self) {
                *QUIT.lock().expect("draft flush lock") = QuitState::ExitAuthorized;
                crate::exit_now(self);
            }
        }

        fn confirm(&self, id: &str, window: &str) {
            confirm_quit(self, id, window);
        }

        fn exit(&self) {
            crate::exit_now(self);
        }

        fn install_on_exit(&self) -> bool {
            app_update::install_on_exit(self)
        }

        fn hand_back(&self, window: Option<&str>) {
            // The logout before the last look stopped the account supervisors.
            crate::resume_after_refused_quit(self);
            if let Some(window) = window {
                draft_editors::focus_window(self, window);
            }
        }
    }

    enum QuitState {
        Idle,
        Flushing(Round),
        ExitAuthorized,
    }

    impl QuitState {
        /// Drafts were acknowledged, then the exit waited: the composers took
        /// edits in between, so the next request asks for them again.
        fn reopen(&mut self) {
            if matches!(self, Self::ExitAuthorized) {
                *self = Self::Idle;
            }
        }

        fn advance(&mut self, id: &str, advance: impl FnOnce(&mut Round) -> Step) -> Step {
            let Self::Flushing(round) = self else {
                return Step::Wait;
            };
            if round.id != id {
                return Step::Wait;
            }
            let step = advance(round);
            match step {
                Step::Exit | Step::QuitAnyway => *self = Self::ExitAuthorized,
                Step::FlushAgain | Step::StayOpen(_) => *self = Self::Idle,
                _ => {}
            }
            step
        }
    }

    static QUIT: Mutex<QuitState> = Mutex::new(QuitState::Idle);

    /// Only main and the composer popouts can hold unsaved drafts.
    pub(crate) fn composer_windows(app: &AppHandle) -> BTreeSet<String> {
        app.webview_windows()
            .into_keys()
            .filter(|label| label == "main" || label.starts_with("compose-"))
            .collect()
    }

    /// A system shutdown takes over: forget the round and its pending dialog.
    #[cfg(target_os = "macos")]
    pub(crate) fn abandon_round() {
        *QUIT.lock().expect("draft flush lock") = QuitState::Idle;
    }

    pub(crate) fn request_exit(app: &AppHandle) -> bool {
        // A shutdown ends the app itself.
        if crate::system_shutting_down() {
            return true;
        }
        let retry = match &*QUIT.lock().expect("draft flush lock") {
            QuitState::ExitAuthorized => return false,
            QuitState::Flushing(round) if round.phase == Phase::Waiting => Some(round.id.clone()),
            QuitState::Flushing(_) => return true,
            QuitState::Idle => None,
        };
        if let Some(id) = retry {
            advance(app, &id, Round::deadline);
            return true;
        }
        if app_update::installation_in_progress(app) {
            return true;
        }

        let windows = composer_windows(app);
        if windows.is_empty() {
            return app_update::install_on_exit(app);
        }
        let round = Round::new(windows);
        let id = round.id.clone();
        *QUIT.lock().expect("draft flush lock") = QuitState::Flushing(round);
        let _ = app.emit("app:flush-drafts", &id);

        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(DRAFT_FLUSH_GRACE).await;
            let _ = app
                .clone()
                .run_on_main_thread(move || advance(&app, &id, Round::deadline));
        });
        true
    }

    /// The last look before leaving, after a wait the composers were still open
    /// through. Returns whether a round has started; it ends the app itself.
    pub(crate) fn recheck_before_exit(app: &AppHandle) -> bool {
        QUIT.lock().expect("draft flush lock").reopen();
        request_exit(app)
    }

    pub(super) fn acknowledge(window: WebviewWindow, id: String, saved: bool) {
        let app = window.app_handle().clone();
        let _ = app.clone().run_on_main_thread(move || {
            #[cfg(target_os = "macos")]
            crate::utils::mac_terminate::acknowledge(window.label(), &id, saved);
            advance(&app, &id, |round| round.acknowledge(window.label(), saved));
        });
    }

    fn advance(app: &AppHandle, id: &str, update: impl FnOnce(&mut Round) -> Step) {
        let step = QUIT.lock().expect("draft flush lock").advance(id, update);
        perform(step, id, app);
    }

    fn confirm_quit(app: &AppHandle, id: &str, window: &str) {
        draft_editors::focus_window(app, window);
        let strings = ui_strings::current();
        // Answered at once, so the choice AppKit makes while terminating is
        // taken before the delegate decides.
        #[cfg(target_os = "macos")]
        if let Some(parent) = app.get_webview_window(window) {
            let (app, id) = (app.clone(), id.to_owned());
            if crate::utils::mac_terminate::quit_sheet(
                &parent,
                &strings.tray_quit,
                &strings.draft_quit_message,
                [
                    &strings.draft_quit_wait,
                    &strings.draft_quit_anyway,
                    &strings.draft_quit_cancel,
                ],
                move |button| {
                    advance(&app, &id, |round| {
                        round.decide(Decision::from_button(button))
                    })
                },
            ) {
                return;
            }
        }
        // Use native UI so a stalled webview cannot make the decision unreachable.
        let dialog = app
            .dialog()
            .message(strings.draft_quit_message)
            .title(strings.tray_quit)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::YesNoCancelCustom(
                strings.draft_quit_wait.clone(),
                strings.draft_quit_anyway.clone(),
                strings.draft_quit_cancel,
            ));
        let dialog = match app.get_webview_window(window) {
            Some(parent) => dialog.parent(&parent),
            None => dialog,
        };
        let app = app.clone();
        let id = id.to_owned();
        dialog.show_with_result(move |result| {
            let decision = match result {
                MessageDialogResult::Custom(label) if label == strings.draft_quit_wait => {
                    Decision::KeepWaiting
                }
                MessageDialogResult::Custom(label) if label == strings.draft_quit_anyway => {
                    Decision::QuitAnyway
                }
                _ => Decision::Cancel,
            };
            let _ = app.clone().run_on_main_thread(move || {
                advance(&app, &id, |round| round.decide(decision));
            });
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn round() -> Round {
            Round::new(BTreeSet::from(["main".into(), "compose-1".into()]))
        }

        #[derive(Default)]
        struct Recorded(std::cell::RefCell<Vec<String>>);

        impl Host for Recorded {
            fn flush_again(&self) {}
            fn confirm(&self, _: &str, _: &str) {}
            fn exit(&self) {
                self.0.borrow_mut().push("exit".into());
            }
            fn install_on_exit(&self) -> bool {
                false
            }
            fn hand_back(&self, window: Option<&str>) {
                self.0
                    .borrow_mut()
                    .push(format!("hand back {}", window.unwrap_or("-")));
            }
        }

        #[test]
        fn every_refusal_hands_the_app_back() {
            let host = Recorded::default();
            // A composer that cannot save, and Cancel in the dialog.
            perform(Step::StayOpen(Some("compose-1".into())), "id", &host);
            perform(Step::StayOpen(None), "id", &host);
            perform(Step::Exit, "id", &host);
            assert_eq!(
                *host.0.borrow(),
                ["hand back compose-1", "hand back -", "exit"]
            );
        }

        #[test]
        fn the_button_appkit_presses_keeps_the_app_waiting() {
            assert_eq!(Decision::from_button(0), Decision::KeepWaiting);
            assert_eq!(Decision::from_button(1), Decision::QuitAnyway);
            assert_eq!(Decision::from_button(2), Decision::Cancel);
        }

        #[test]
        fn a_wait_after_the_acknowledgements_asks_for_the_drafts_again() {
            let mut state = QuitState::Flushing(round());
            let id = match &state {
                QuitState::Flushing(round) => round.id.clone(),
                _ => unreachable!(),
            };
            assert_eq!(
                state.advance(&id, |r| r.acknowledge("main", true)),
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, |r| r.acknowledge("compose-1", true)),
                Step::Exit
            );
            // Authorized: a second request would let the exit through unasked.
            assert!(matches!(state, QuitState::ExitAuthorized));
            state.reopen();
            assert!(matches!(state, QuitState::Idle));
            // A round in progress is left alone.
            let mut flushing = QuitState::Flushing(round());
            flushing.reopen();
            assert!(matches!(flushing, QuitState::Flushing(_)));
        }

        #[test]
        fn only_each_expected_window_can_acknowledge_once() {
            let mut round = round();
            assert_eq!(round.acknowledge("message-file-1", false), Step::Wait);
            assert_eq!(round.acknowledge("tray-popover", true), Step::Wait);
            assert_eq!(round.acknowledge("main", true), Step::Wait);
            assert_eq!(round.acknowledge("main", true), Step::Wait);
            assert_eq!(round.acknowledge("compose-1", true), Step::Exit);
        }

        #[test]
        fn a_failed_save_leaves_the_app_open_and_focuses_the_composer() {
            let mut round = round();
            assert_eq!(round.acknowledge("compose-1", false), Step::Wait);
            assert_eq!(
                round.acknowledge("main", true),
                Step::StayOpen(Some("compose-1".into()))
            );
            assert_eq!(round.deadline(), Step::Wait);
        }

        #[tokio::test]
        async fn a_save_taking_longer_than_one_second_waits_for_the_user() {
            let mut round = round();
            assert_eq!(round.acknowledge("main", true), Step::Wait);
            tokio::time::sleep(DRAFT_FLUSH_GRACE).await;
            assert_eq!(round.deadline(), Step::Confirm("compose-1".into()));
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(round.acknowledge("compose-1", true), Step::Wait);
            assert_eq!(round.decide(Decision::KeepWaiting), Step::FlushAgain);
        }

        #[test]
        fn a_frozen_composer_can_be_left_open_or_explicitly_quit() {
            let round = round();
            let cancelled = round.id.clone();
            let mut state = QuitState::Flushing(round);
            assert_eq!(
                state.advance(&cancelled, Round::deadline),
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state.advance(&cancelled, |round| round.decide(Decision::Cancel)),
                Step::StayOpen(None)
            );
            assert!(matches!(state, QuitState::Idle));

            let next = self::round();
            let id = next.id.clone();
            state = QuitState::Flushing(next);
            assert_eq!(
                state.advance(&cancelled, |round| round.acknowledge("compose-1", true)),
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, Round::deadline),
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state.advance(&id, |round| round.decide(Decision::KeepWaiting)),
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, Round::deadline),
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state.advance(&id, |round| round.decide(Decision::QuitAnyway)),
                Step::QuitAnyway
            );
            assert!(matches!(state, QuitState::ExitAuthorized));
        }
    }
}
