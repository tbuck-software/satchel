//! macOS asks for the keychain password without saying why. Keychain calls
//! stay silent until the app has explained itself, consent covers one call on
//! the entry that asked, and a refusal is remembered so nothing asks again.

/// Message key: reading would make the system ask, so explain first.
pub const KEYCHAIN_PROMPT_PENDING: &str = "backend.errors.keychainPromptPending";
/// Message key: the system's question was denied or cancelled.
pub const KEYCHAIN_ACCESS_DENIED: &str = "backend.errors.keychainAccessDenied";

/// Message key: the key store did not answer.
pub const CREDENTIAL_KEY_UNAVAILABLE: &str = "backend.errors.credentialKeyUnavailable";
/// Leads the diagnostic of any other failure to load the key.
pub(crate) const KEY_UNAVAILABLE_PREFIX: &str = "credential key unavailable";

/// What a stored queue error contains while its action waits for the key.
pub const KEY_UNAVAILABLE_MARKERS: [&str; 3] = [
    KEYCHAIN_PROMPT_PENDING,
    KEYCHAIN_ACCESS_DENIED,
    CREDENTIAL_KEY_UNAVAILABLE,
];

/// The key cannot be read now but may be later. A lost key is not this.
pub fn is_key_unavailable(error: &str) -> bool {
    error.contains(KEY_UNAVAILABLE_PREFIX)
        || KEY_UNAVAILABLE_MARKERS
            .iter()
            .any(|marker| error.contains(marker))
}

/// The key may well be there; the user has not let us read it.
pub fn is_keychain_access_error(error: &str) -> bool {
    error == KEYCHAIN_PROMPT_PENDING || error == KEYCHAIN_ACCESS_DENIED
}

#[cfg(desktop)]
pub(crate) use gate::*;

#[cfg(desktop)]
mod gate {
    use super::{KEYCHAIN_ACCESS_DENIED, KEYCHAIN_PROMPT_PENDING};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const USER_CANCELED: i32 = -128;
    const AUTH_FAILED: i32 = -25293;
    const INTERACTION_NOT_ALLOWED: i32 = -25308;

    /// A failed keychain call, with the platform's status code where there is one.
    pub(crate) struct KeychainFailure {
        pub(crate) status: Option<i32>,
        pub(crate) message: String,
    }

    impl KeychainFailure {
        pub(crate) fn other(message: impl ToString) -> Self {
            Self {
                status: None,
                message: message.to_string(),
            }
        }

        pub(crate) fn keyring(error: &keyring::Error) -> Self {
            #[cfg(target_os = "macos")]
            let status = match error {
                keyring::Error::PlatformFailure(source)
                | keyring::Error::NoStorageAccess(source) => source
                    .downcast_ref::<keyring_security_framework::base::Error>()
                    .map(|source| source.code()),
                _ => None,
            };
            #[cfg(not(target_os = "macos"))]
            let status = None;
            Self {
                status,
                message: error.to_string(),
            }
        }
    }

    /// The process-wide switch for the system's keychain questions.
    pub(crate) trait InteractionSwitch: Sync {
        fn allowed(&self) -> Result<bool, i32>;
        fn set_allowed(&self, allowed: bool) -> Result<(), i32>;
    }

    pub(crate) struct SystemSwitch;

    #[cfg(target_os = "macos")]
    impl InteractionSwitch for SystemSwitch {
        fn allowed(&self) -> Result<bool, i32> {
            let mut state = 0;
            // SAFETY: the call only writes the flag it is handed.
            let code = unsafe {
                security_framework_sys::keychain::SecKeychainGetUserInteractionAllowed(&mut state)
            };
            if code == 0 {
                Ok(state != 0)
            } else {
                Err(code)
            }
        }

        fn set_allowed(&self, allowed: bool) -> Result<(), i32> {
            // SAFETY: takes the flag by value.
            let code = unsafe {
                security_framework_sys::keychain::SecKeychainSetUserInteractionAllowed(u8::from(
                    allowed,
                ))
            };
            if code == 0 {
                Ok(())
            } else {
                Err(code)
            }
        }
    }

    /// Other stores have no such switch.
    #[cfg(not(target_os = "macos"))]
    impl InteractionSwitch for SystemSwitch {
        fn allowed(&self) -> Result<bool, i32> {
            Ok(true)
        }

        fn set_allowed(&self, _: bool) -> Result<(), i32> {
            Ok(())
        }
    }

    /// Entries by what the user has been told about them.
    #[derive(Default)]
    struct Entries {
        /// The system would have asked; nobody has explained why yet.
        pending: Vec<String>,
        /// Explained: the next call may ask.
        consented: Vec<String>,
        denied: Vec<String>,
        /// Keys read after the user was asked.
        answered: Vec<(String, [u8; 32])>,
    }

    pub(crate) struct PromptGate {
        entries: Mutex<Entries>,
        /// Held for every keychain call: the switch is process-wide.
        turn: Mutex<()>,
        switch: &'static dyn InteractionSwitch,
    }

    /// The process's gate in front of the OS keychain.
    pub(crate) static GATE: PromptGate = PromptGate::new(&SystemSwitch);

    /// Puts the switch back as it was found.
    struct Restore {
        switch: &'static dyn InteractionSwitch,
        allowed: bool,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Err(status) = self.switch.set_allowed(self.allowed) {
                tracing::warn!(status, "keychain prompts could not be restored");
            }
        }
    }

    fn remember(list: &mut Vec<String>, account: &str) {
        if !list.iter().any(|entry| entry == account) {
            list.push(account.to_string());
        }
    }

    impl PromptGate {
        pub(crate) const fn new(switch: &'static dyn InteractionSwitch) -> Self {
            Self {
                entries: Mutex::new(Entries {
                    pending: Vec::new(),
                    consented: Vec::new(),
                    denied: Vec::new(),
                    answered: Vec::new(),
                }),
                turn: Mutex::new(()),
                switch,
            }
        }

        fn entries(&self) -> MutexGuard<'_, Entries> {
            self.entries.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// The user has read why the system will ask, or wants to try again:
        /// each entry waiting or refused may ask once.
        pub(crate) fn consent(&self) {
            let mut entries = self.entries();
            let mut asked = std::mem::take(&mut entries.pending);
            asked.append(&mut entries.denied);
            for account in asked {
                remember(&mut entries.consented, &account);
            }
        }

        /// Reads a key entry. One the user was asked for is kept for the
        /// process: after "Allow" once, the next read would ask again.
        pub(crate) fn read_key(
            &self,
            account: &str,
            read: impl FnOnce() -> Result<Option<[u8; 32]>, KeychainFailure>,
        ) -> Result<Option<[u8; 32]>, String> {
            let asking = {
                let entries = self.entries();
                if let Some((_, key)) = entries.answered.iter().find(|(name, _)| name == account) {
                    return Ok(Some(*key));
                }
                entries.consented.iter().any(|entry| entry == account)
            };
            let key = self.run(account, read)?;
            if let (true, Some(key)) = (asking, key) {
                self.entries().answered.push((account.to_string(), key));
            }
            Ok(key)
        }

        /// Writes or deletes an entry.
        pub(crate) fn change<T>(
            &self,
            account: &str,
            call: impl FnOnce() -> Result<T, KeychainFailure>,
        ) -> Result<T, String> {
            self.entries().answered.retain(|(name, _)| name != account);
            self.run(account, call)
        }

        /// The kept keys turned out wrong: read the keychain again.
        pub(crate) fn forget_keys(&self) {
            self.entries().answered.clear();
        }

        /// Runs one keychain call on `account`, asking the user only with consent.
        pub(crate) fn run<T>(
            &self,
            account: &str,
            call: impl FnOnce() -> Result<T, KeychainFailure>,
        ) -> Result<T, String> {
            let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
            let interactive = {
                let mut entries = self.entries();
                if entries.denied.iter().any(|entry| entry == account) {
                    return Err(KEYCHAIN_ACCESS_DENIED.to_string());
                }
                let before = entries.consented.len();
                entries.consented.retain(|entry| entry != account);
                entries.consented.len() < before
            };
            let result = if interactive {
                call()
            } else {
                // No call at all unless the question is certainly switched off.
                let Some(_restore) = self.silence() else {
                    remember(&mut self.entries().pending, account);
                    return Err(KEYCHAIN_PROMPT_PENDING.to_string());
                };
                call()
            };
            result.map_err(|failure| match failure.status {
                Some(USER_CANCELED | AUTH_FAILED | INTERACTION_NOT_ALLOWED) if !interactive => {
                    remember(&mut self.entries().pending, account);
                    KEYCHAIN_PROMPT_PENDING.to_string()
                }
                Some(USER_CANCELED | AUTH_FAILED) => {
                    remember(&mut self.entries().denied, account);
                    KEYCHAIN_ACCESS_DENIED.to_string()
                }
                _ => failure.message,
            })
        }

        fn silence(&self) -> Option<Restore> {
            let silenced = self.switch.allowed().and_then(|allowed| {
                self.switch.set_allowed(false)?;
                Ok(Restore {
                    switch: self.switch,
                    allowed,
                })
            });
            silenced
                .inspect_err(|status| {
                    tracing::warn!(status, "keychain prompts could not be switched off")
                })
                .ok()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Switch {
            allowed: AtomicBool,
            broken: bool,
        }

        impl InteractionSwitch for Switch {
            fn allowed(&self) -> Result<bool, i32> {
                Ok(self.allowed.load(Ordering::SeqCst))
            }

            fn set_allowed(&self, allowed: bool) -> Result<(), i32> {
                if self.broken {
                    return Err(-4);
                }
                self.allowed.store(allowed, Ordering::SeqCst);
                Ok(())
            }
        }

        fn switch(allowed: bool, broken: bool) -> &'static Switch {
            Box::leak(Box::new(Switch {
                allowed: AtomicBool::new(allowed),
                broken,
            }))
        }

        fn status(code: i32) -> Result<(), KeychainFailure> {
            Err(KeychainFailure {
                status: Some(code),
                message: format!("status {code}"),
            })
        }

        /// What the system would see: whether it may ask during the call.
        fn may_ask(gate: &PromptGate, switch: &Switch, account: &str) -> bool {
            gate.run(account, || Ok(switch.allowed.load(Ordering::SeqCst)))
                .unwrap()
        }

        #[test]
        fn consent_covers_one_call_on_the_entry_that_asked() {
            let switch = switch(true, false);
            let gate = PromptGate::new(switch);
            for code in [USER_CANCELED, AUTH_FAILED, INTERACTION_NOT_ALLOWED] {
                assert_eq!(
                    gate.run("a", || status(code)).unwrap_err(),
                    KEYCHAIN_PROMPT_PENDING
                );
            }
            gate.consent();
            assert!(!may_ask(&gate, switch, "b"), "another entry never asked");
            assert!(may_ask(&gate, switch, "a"));
            assert!(!may_ask(&gate, switch, "a"), "spent");
            assert!(switch.allowed.load(Ordering::SeqCst), "restored");
        }

        #[test]
        fn the_previous_setting_survives_a_silent_call() {
            let off = switch(false, false);
            let gate = PromptGate::new(off);
            assert!(!may_ask(&gate, off, "a"));
            assert!(!off.allowed.load(Ordering::SeqCst), "left as found");
        }

        #[test]
        fn nothing_is_read_when_the_question_cannot_be_switched_off() {
            let gate = PromptGate::new(switch(true, true));
            let result: Result<(), _> = gate.run("a", || panic!("the entry must not be touched"));
            assert_eq!(result.unwrap_err(), KEYCHAIN_PROMPT_PENDING);
        }

        #[test]
        fn a_refusal_is_not_asked_again_until_the_user_retries() {
            for code in [USER_CANCELED, AUTH_FAILED] {
                let switch = switch(true, false);
                let gate = PromptGate::new(switch);
                gate.run("a", || status(INTERACTION_NOT_ALLOWED))
                    .unwrap_err();
                gate.consent();
                assert_eq!(
                    gate.run("a", || status(code)).unwrap_err(),
                    KEYCHAIN_ACCESS_DENIED
                );
                let again: Result<(), _> =
                    gate.run("a", || panic!("a refused entry must not be touched again"));
                assert_eq!(again.unwrap_err(), KEYCHAIN_ACCESS_DENIED);
                // Another entry was not refused.
                assert!(gate.run("b", || Ok(())).is_ok());
                gate.consent();
                assert!(may_ask(&gate, switch, "a"));
            }
        }

        #[test]
        fn a_locked_or_broken_store_is_not_a_refusal() {
            let gate = PromptGate::new(switch(true, false));
            for code in [INTERACTION_NOT_ALLOWED, -25291] {
                gate.run("a", || status(INTERACTION_NOT_ALLOWED))
                    .unwrap_err();
                gate.consent();
                assert_eq!(
                    gate.run("a", || status(code)).unwrap_err(),
                    format!("status {code}")
                );
            }
            assert!(gate.run("a", || Ok(())).is_ok());
        }

        #[test]
        fn a_key_allowed_once_is_not_asked_for_twice() {
            let gate = PromptGate::new(switch(true, false));
            let asks = || -> Result<Option<[u8; 32]>, KeychainFailure> {
                status(INTERACTION_NOT_ALLOWED).map(|()| None)
            };
            gate.read_key("a", asks).unwrap_err();
            gate.consent();
            assert_eq!(gate.read_key("a", || Ok(Some([1; 32]))), Ok(Some([1; 32])));
            assert_eq!(gate.read_key("a", || panic!("kept")), Ok(Some([1; 32])));
            // A write replaces what was kept.
            gate.change("a", || Ok(())).unwrap();
            assert_eq!(gate.read_key("a", || Ok(None)), Ok(None));
            // A silent read is not kept: the entry may change under us.
            assert_eq!(gate.read_key("b", || Ok(Some([2; 32]))), Ok(Some([2; 32])));
            assert_eq!(gate.read_key("b", || Ok(None)), Ok(None));
        }

        #[test]
        fn keychain_calls_take_turns() {
            let switch = switch(true, false);
            let gate: &'static PromptGate = Box::leak(Box::new(PromptGate::new(switch)));
            gate.run("a", || status(INTERACTION_NOT_ALLOWED))
                .unwrap_err();
            gate.consent();
            let (inside, entered) = std::sync::mpsc::channel();
            let (release, wait) = std::sync::mpsc::channel::<()>();
            // A question is on screen: the user has not answered yet.
            let asking = std::thread::spawn(move || {
                gate.run("a", || {
                    inside.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(switch.allowed.load(Ordering::SeqCst))
                })
            });
            entered.recv().unwrap();
            let silent = std::thread::spawn(move || {
                gate.run("b", || Ok(switch.allowed.load(Ordering::SeqCst)))
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!silent.is_finished(), "waits for the question to close");
            assert!(
                switch.allowed.load(Ordering::SeqCst),
                "not switched off under it"
            );
            release.send(()).unwrap();
            assert_eq!(asking.join().unwrap(), Ok(true));
            assert_eq!(silent.join().unwrap(), Ok(false));
        }
    }
}
