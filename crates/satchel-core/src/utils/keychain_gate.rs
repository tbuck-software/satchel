//! macOS asks for the keychain password without saying why. Reads stay silent
//! until the app has explained itself, and a refusal is remembered so no
//! background task asks again.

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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};

    const USER_CANCELED: i32 = -128;
    const AUTH_FAILED: i32 = -25293;
    const INTERACTION_NOT_ALLOWED: i32 = -25308;

    /// A failed read, with the platform's status code where there is one.
    pub(crate) struct ReadFailure {
        pub(crate) status: Option<i32>,
        pub(crate) message: String,
    }

    impl ReadFailure {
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

    pub(crate) struct PromptGate {
        allowed: AtomicBool,
        denied: Mutex<Vec<String>>,
    }

    /// The process's gate in front of the OS keychain.
    pub(crate) static GATE: PromptGate = PromptGate::new();

    impl PromptGate {
        pub(crate) const fn new() -> Self {
            Self {
                allowed: AtomicBool::new(false),
                denied: Mutex::new(Vec::new()),
            }
        }

        /// The user has read the explanation, or asked to try again.
        pub(crate) fn allow(&self) {
            self.denied
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            self.allowed.store(true, Ordering::SeqCst);
        }

        /// Runs `read`, telling it whether the system may ask the user.
        pub(crate) fn read<T>(
            &self,
            account: &str,
            read: impl FnOnce(bool) -> Result<T, ReadFailure>,
        ) -> Result<T, String> {
            let refused = |denied: &Vec<String>| denied.iter().any(|entry| entry == account);
            if refused(&self.denied.lock().unwrap_or_else(PoisonError::into_inner)) {
                return Err(KEYCHAIN_ACCESS_DENIED.to_string());
            }
            let interactive = self.allowed.load(Ordering::SeqCst);
            read(interactive).map_err(|failure| match failure.status {
                Some(USER_CANCELED | AUTH_FAILED | INTERACTION_NOT_ALLOWED) if !interactive => {
                    KEYCHAIN_PROMPT_PENDING.to_string()
                }
                Some(USER_CANCELED | AUTH_FAILED) => {
                    self.denied
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(account.to_string());
                    KEYCHAIN_ACCESS_DENIED.to_string()
                }
                _ => failure.message,
            })
        }
    }

    /// Makes reads fail instead of asking, while the returned guard lives. The
    /// setting is process-wide, so silent reads take turns.
    #[cfg(target_os = "macos")]
    pub(crate) fn silence_prompts() -> impl Sized {
        use security_framework::os::macos::keychain::SecKeychain;
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        // Fields drop in order: prompts come back before the next one's turn.
        (SecKeychain::disable_user_interaction().ok(), turn)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn status(code: i32) -> Result<(), ReadFailure> {
            Err(ReadFailure {
                status: Some(code),
                message: format!("status {code}"),
            })
        }

        #[test]
        fn a_read_that_would_ask_waits_for_the_explanation() {
            let gate = PromptGate::new();
            for code in [USER_CANCELED, AUTH_FAILED, INTERACTION_NOT_ALLOWED] {
                let result = gate.read("a", |interactive| {
                    assert!(!interactive);
                    status(code)
                });
                assert_eq!(result.unwrap_err(), KEYCHAIN_PROMPT_PENDING);
            }
            // Nothing was refused: once explained, the system may ask.
            gate.allow();
            assert_eq!(gate.read("a", Ok), Ok(true));
        }

        #[test]
        fn a_refusal_is_not_asked_again_until_the_user_retries() {
            for code in [USER_CANCELED, AUTH_FAILED] {
                let gate = PromptGate::new();
                gate.allow();
                assert_eq!(
                    gate.read("a", |_| status(code)).unwrap_err(),
                    KEYCHAIN_ACCESS_DENIED
                );
                let again: Result<(), _> =
                    gate.read("a", |_| panic!("a refused entry must not be read again"));
                assert_eq!(again.unwrap_err(), KEYCHAIN_ACCESS_DENIED);
                // Another entry was not refused.
                assert!(gate.read("b", |_| Ok(())).is_ok());
                gate.allow();
                assert!(gate.read("a", |_| Ok(())).is_ok());
            }
        }

        #[test]
        fn a_locked_or_broken_store_is_not_a_refusal() {
            let gate = PromptGate::new();
            gate.allow();
            for code in [INTERACTION_NOT_ALLOWED, -25291] {
                assert_eq!(
                    gate.read("a", |_| status(code)).unwrap_err(),
                    format!("status {code}")
                );
            }
            assert!(gate.read("a", |_| Ok(())).is_ok());
        }
    }
}
