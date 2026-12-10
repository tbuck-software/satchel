//! Quit waits for acknowledgements from the IPC callers in the current round.

#[tauri::command]
pub fn acknowledge_draft_flush(window: tauri::WebviewWindow, round_id: String, saved: bool) {
    #[cfg(desktop)]
    desktop::acknowledge(window, round_id, saved);
    #[cfg(mobile)]
    let _ = (window, round_id, saved);
}

#[cfg(target_os = "macos")]
pub(crate) use desktop::{abandon_round, composer_windows, warning_shown};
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

    /// Takes an open quit warning down again. Main thread only.
    type Dismiss = Box<dyn FnOnce() + Send>;

    struct Round {
        id: String,
        pending: BTreeSet<String>,
        failed: Option<String>,
        phase: Phase,
        /// The warning on screen, if it is one that can be taken down.
        sheet: Option<Dismiss>,
    }

    impl Round {
        fn new(windows: BTreeSet<String>) -> Self {
            Self {
                id: uuid::Uuid::new_v4().to_string(),
                pending: windows,
                failed: None,
                phase: Phase::Saving,
                sheet: None,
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
            if !self.pending.is_empty() {
                return Step::Wait;
            }
            // The user answers: for a failed save, or a dialog that stays up.
            if self.phase == Phase::Confirming && (self.sheet.is_none() || self.failed.is_some()) {
                return Step::Wait;
            }
            match &self.failed {
                Some(window) => Step::StayOpen(Some(window.clone())),
                None if self.phase == Phase::Saving => Step::Exit,
                // Other windows could have been edited while we waited.
                None => Step::FlushAgain,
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
            // Its button closed it.
            self.sheet = None;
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
        /// The dialog's buttons in order. A sheet AppKit ends itself reports a
        /// negative index, which decides nothing.
        #[cfg(any(target_os = "macos", test))]
        fn from_button(index: isize) -> Self {
            match index {
                ..=0 => Self::KeepWaiting,
                1 => Self::QuitAnyway,
                _ => Self::Cancel,
            }
        }
    }

    /// What a step does to the app.
    trait Host {
        fn flush_again(&self);
        /// Returns how to take the warning down, when it can be.
        fn confirm(&self, id: &str, window: &str) -> Option<Dismiss>;
        fn exit(&self);
        /// `false` when there is no update to install.
        fn install_on_exit(&self) -> bool;
        /// The quit is off and the app stays.
        fn hand_back(&self, window: Option<&str>);
    }

    fn drive(
        quit: &Mutex<QuitState>,
        id: &str,
        update: impl FnOnce(&mut Round) -> Step,
        host: &impl Host,
    ) {
        let (step, sheet) = quit.lock().expect("draft flush lock").advance(id, update);
        // The round is over, so what the closing sheet answers is ignored.
        if let Some(dismiss) = sheet {
            dismiss();
        }
        if let Some(shown) = perform(step, id, host) {
            quit.lock().expect("draft flush lock").show(id, shown);
        }
    }

    /// Returns the warning a step put up.
    fn perform(step: Step, id: &str, host: &impl Host) -> Option<Dismiss> {
        match step {
            Step::Wait => {}
            Step::StayOpen(window) => host.hand_back(window.as_deref()),
            Step::FlushAgain => host.flush_again(),
            Step::Confirm(window) => return host.confirm(id, &window),
            Step::Exit if host.install_on_exit() => {
                // The updater owns this exit. A failed install leaves Quit available.
                *QUIT.lock().expect("draft flush lock") = QuitState::Idle;
            }
            Step::Exit | Step::QuitAnyway => host.exit(),
        }
        None
    }

    impl Host for AppHandle {
        fn flush_again(&self) {
            if !request_exit(self) {
                *QUIT.lock().expect("draft flush lock") = QuitState::ExitAuthorized;
                crate::exit_now(self);
            }
        }

        fn confirm(&self, id: &str, window: &str) -> Option<Dismiss> {
            confirm_quit(self, id, window)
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

        /// A step that ends the round also hands over its open warning.
        fn advance(
            &mut self,
            id: &str,
            advance: impl FnOnce(&mut Round) -> Step,
        ) -> (Step, Option<Dismiss>) {
            let Self::Flushing(round) = self else {
                return (Step::Wait, None);
            };
            if round.id != id {
                return (Step::Wait, None);
            }
            let step = advance(round);
            let sheet = match step {
                Step::Wait | Step::Confirm(_) => None,
                _ => round.sheet.take(),
            };
            match step {
                Step::Exit | Step::QuitAnyway => *self = Self::ExitAuthorized,
                Step::FlushAgain | Step::StayOpen(_) => *self = Self::Idle,
                _ => {}
            }
            (step, sheet)
        }

        fn show(&mut self, id: &str, sheet: Dismiss) {
            if let Self::Flushing(round) = self {
                if round.id == id {
                    round.sheet = Some(sheet);
                }
            }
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

    /// The quit warning is up and waits for the user.
    #[cfg(target_os = "macos")]
    pub(crate) fn warning_shown() -> bool {
        matches!(
            &*QUIT.lock().expect("draft flush lock"),
            QuitState::Flushing(round) if round.phase == Phase::Confirming
        )
    }

    /// A system shutdown takes over: forget the round and its pending dialog.
    #[cfg(target_os = "macos")]
    pub(crate) fn abandon_round() {
        let state = std::mem::replace(
            &mut *QUIT.lock().expect("draft flush lock"),
            QuitState::Idle,
        );
        if let QuitState::Flushing(Round {
            sheet: Some(dismiss),
            ..
        }) = state
        {
            dismiss();
        }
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
        drive(&QUIT, id, update, app);
    }

    fn confirm_quit(app: &AppHandle, id: &str, window: &str) -> Option<Dismiss> {
        draft_editors::focus_window(app, window);
        let strings = ui_strings::current();
        // Answered at once, so the choice AppKit makes while terminating is
        // taken before the delegate decides.
        #[cfg(target_os = "macos")]
        if let Some(parent) = app.get_webview_window(window) {
            let (app, id) = (app.clone(), id.to_owned());
            if let Some(dismiss) = crate::utils::mac_terminate::quit_sheet(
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
                return Some(dismiss);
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
        None
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Arc;

        use super::*;

        fn round() -> Round {
            Round::new(BTreeSet::from(["main".into(), "compose-1".into()]))
        }

        #[derive(Default)]
        struct Recorded {
            log: Arc<Mutex<Vec<String>>>,
            /// Set when the warning is a sheet that can be taken down.
            sheet_over: Option<Arc<Mutex<QuitState>>>,
        }

        impl Recorded {
            fn push(&self, entry: impl Into<String>) {
                self.log.lock().unwrap().push(entry.into());
            }

            fn entries(&self) -> Vec<String> {
                self.log.lock().unwrap().clone()
            }
        }

        impl Host for Recorded {
            fn flush_again(&self) {
                self.push("flush again");
            }
            fn confirm(&self, id: &str, window: &str) -> Option<Dismiss> {
                self.push(format!("confirm {window}"));
                let quit = self.sheet_over.clone()?;
                let (log, id) = (self.log.clone(), id.to_owned());
                Some(Box::new(move || {
                    log.lock().unwrap().push("dismiss".into());
                    // AppKit answers a sheet it closes; that must change nothing.
                    let (step, _) = quit
                        .lock()
                        .unwrap()
                        .advance(&id, |round| round.decide(Decision::Cancel));
                    assert_eq!(step, Step::Wait);
                }))
            }
            fn exit(&self) {
                self.push("exit");
            }
            fn install_on_exit(&self) -> bool {
                false
            }
            fn hand_back(&self, window: Option<&str>) {
                self.push(format!("hand back {}", window.unwrap_or("-")));
            }
        }

        /// A round whose first composer answered and whose second is slow.
        fn warned(sheet: bool) -> (Arc<Mutex<QuitState>>, String, Recorded) {
            let round = round();
            let id = round.id.clone();
            let quit = Arc::new(Mutex::new(QuitState::Flushing(round)));
            let host = Recorded {
                sheet_over: sheet.then(|| quit.clone()),
                ..Recorded::default()
            };
            drive(&quit, &id, |r| r.acknowledge("main", true), &host);
            drive(&quit, &id, Round::deadline, &host);
            (quit, id, host)
        }

        #[test]
        fn every_refusal_hands_the_app_back() {
            let host = Recorded::default();
            // A composer that cannot save, and Cancel in the dialog.
            perform(Step::StayOpen(Some("compose-1".into())), "id", &host);
            perform(Step::StayOpen(None), "id", &host);
            perform(Step::Exit, "id", &host);
            assert_eq!(
                host.entries(),
                ["hand back compose-1", "hand back -", "exit"]
            );
        }

        #[test]
        fn a_sheet_appkit_ends_keeps_the_app_waiting() {
            assert_eq!(Decision::from_button(-2001), Decision::KeepWaiting);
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
                state.advance(&id, |r| r.acknowledge("main", true)).0,
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, |r| r.acknowledge("compose-1", true)).0,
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

        #[test]
        fn a_slow_save_that_arrives_takes_the_sheet_down_and_looks_again() {
            let (quit, id, host) = warned(true);
            drive(&quit, &id, |r| r.acknowledge("compose-1", true), &host);
            assert_eq!(
                host.entries(),
                ["confirm compose-1", "dismiss", "flush again"]
            );
            assert!(matches!(*quit.lock().unwrap(), QuitState::Idle));
        }

        #[test]
        fn a_slow_save_that_fails_leaves_the_sheet_to_the_user() {
            let (quit, id, host) = warned(true);
            drive(&quit, &id, |r| r.acknowledge("compose-1", false), &host);
            assert_eq!(host.entries(), ["confirm compose-1"]);
            drive(&quit, &id, |r| r.decide(Decision::KeepWaiting), &host);
            // Its button closed the sheet: nothing is left to dismiss.
            assert_eq!(host.entries(), ["confirm compose-1", "hand back compose-1"]);
        }

        #[test]
        fn a_dialog_that_cannot_be_taken_down_keeps_waiting_for_its_answer() {
            let (quit, id, host) = warned(false);
            drive(&quit, &id, |r| r.acknowledge("compose-1", true), &host);
            assert_eq!(host.entries(), ["confirm compose-1"]);
            drive(&quit, &id, |r| r.decide(Decision::KeepWaiting), &host);
            assert_eq!(host.entries(), ["confirm compose-1", "flush again"]);
        }

        #[test]
        fn a_frozen_composer_can_be_left_open_or_explicitly_quit() {
            let round = round();
            let cancelled = round.id.clone();
            let mut state = QuitState::Flushing(round);
            assert_eq!(
                state.advance(&cancelled, Round::deadline).0,
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state
                    .advance(&cancelled, |round| round.decide(Decision::Cancel))
                    .0,
                Step::StayOpen(None)
            );
            assert!(matches!(state, QuitState::Idle));

            let next = self::round();
            let id = next.id.clone();
            state = QuitState::Flushing(next);
            assert_eq!(
                state
                    .advance(&cancelled, |round| round.acknowledge("compose-1", true))
                    .0,
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, Round::deadline).0,
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state
                    .advance(&id, |round| round.decide(Decision::KeepWaiting))
                    .0,
                Step::Wait
            );
            assert_eq!(
                state.advance(&id, Round::deadline).0,
                Step::Confirm("compose-1".into())
            );
            assert_eq!(
                state
                    .advance(&id, |round| round.decide(Decision::QuitAnyway))
                    .0,
                Step::QuitAnyway
            );
            assert!(matches!(state, QuitState::ExitAuthorized));
        }
    }
}
