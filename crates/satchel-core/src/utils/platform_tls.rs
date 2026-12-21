//! The operating system's certificate verifier, as mail transports use it on
//! mobile.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

#[cfg(target_os = "android")]
#[allow(non_snake_case)]
#[no_mangle]
pub extern "system" fn Java_de_tbuck_satchel_MainActivity_initializePlatformTls(
    mut env: jni::JNIEnv<'_>,
    activity: jni::objects::JObject<'_>,
) -> jni::sys::jboolean {
    match rustls_platform_verifier::android::init_with_env(&mut env, activity) {
        Ok(()) => jni::sys::JNI_TRUE,
        Err(error) => {
            tracing::error!(%error, "failed to initialize Android platform TLS verification");
            jni::sys::JNI_FALSE
        }
    }
}

/// Stack of the thread a certificate is checked on.
const VERIFY_THREAD_STACK_BYTES: usize = 2 * 1024 * 1024;

/// Checks the certificate chain on a thread of its own.
///
/// On Android the platform verifier attaches the calling thread to the JVM
/// and runs `CertificateVerifier.verifyCertificateChain` (Kotlin, then the
/// system's `TrustManager`) on that thread's stack. The handshake runs inside
/// whatever future connected, and in a debug build that future can leave too
/// little of a tokio worker's stack: ART then throws `StackOverflowError` on
/// entry, the check fails, and a server with a valid certificate is refused.
/// A fresh thread gives the Java side the same stack however deep the caller
/// was. The handshake already blocks its worker for the check; the extra
/// thread adds its start-up, which is small next to the round trips around it.
#[derive(Debug)]
pub struct OwnThreadVerifier {
    inner: Arc<dyn ServerCertVerifier>,
}

impl OwnThreadVerifier {
    pub fn new(inner: Arc<dyn ServerCertVerifier>) -> Self {
        Self { inner }
    }
}

impl ServerCertVerifier for OwnThreadVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        std::thread::scope(|scope| {
            let check = std::thread::Builder::new()
                .name("satchel-tls-verify".into())
                .stack_size(VERIFY_THREAD_STACK_BYTES)
                .spawn_scoped(scope, || {
                    self.inner.verify_server_cert(
                        end_entity,
                        intermediates,
                        server_name,
                        ocsp_response,
                        now,
                    )
                })
                .map_err(|error| {
                    rustls::Error::General(format!(
                        "could not start the certificate check: {error}"
                    ))
                })?;
            check
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.inner.requires_raw_public_keys()
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        self.inner.root_hint_subjects()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records the thread each check ran on and answers with `verdict`.
    #[derive(Debug)]
    struct Recording {
        threads: Mutex<Vec<Option<String>>>,
        verdict: fn() -> Result<ServerCertVerified, rustls::Error>,
    }

    impl ServerCertVerifier for Recording {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            assert_eq!(end_entity.as_ref(), b"leaf");
            assert_eq!(server_name.to_str(), "imap.example.test");
            self.threads
                .lock()
                .unwrap()
                .push(std::thread::current().name().map(str::to_string));
            (self.verdict)()
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Ok(HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    }

    fn check(
        verdict: fn() -> Result<ServerCertVerified, rustls::Error>,
    ) -> (Arc<Recording>, Result<ServerCertVerified, rustls::Error>) {
        let inner = Arc::new(Recording {
            threads: Mutex::new(Vec::new()),
            verdict,
        });
        let verifier = OwnThreadVerifier::new(inner.clone());
        let name = ServerName::try_from("imap.example.test").unwrap();
        let result = verifier.verify_server_cert(
            &CertificateDer::from(&b"leaf"[..]),
            &[],
            &name,
            &[],
            UnixTime::now(),
        );
        (inner, result)
    }

    #[test]
    fn the_chain_is_checked_on_a_thread_of_its_own() {
        let (inner, result) = check(|| Ok(ServerCertVerified::assertion()));
        assert!(result.is_ok());
        assert_eq!(
            *inner.threads.lock().unwrap(),
            vec![Some("satchel-tls-verify".to_string())]
        );
    }

    #[test]
    fn a_refusal_comes_back_unchanged() {
        let (_, result) = check(|| {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        });
        assert_eq!(
            result.unwrap_err(),
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
        );
    }

    #[test]
    fn the_rest_of_the_handshake_goes_to_the_inner_verifier() {
        let inner = Arc::new(Recording {
            threads: Mutex::new(Vec::new()),
            verdict: || Ok(ServerCertVerified::assertion()),
        });
        let verifier = OwnThreadVerifier::new(inner);
        assert_eq!(
            verifier.supported_verify_schemes(),
            vec![SignatureScheme::ED25519]
        );
    }
}
