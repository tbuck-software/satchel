//! Pinned local certificates, end to end: real TLS handshakes against an IMAP
//! and an SMTP server on 127.0.0.1 that present what Proton Mail Bridge does,
//! a self-signed certificate marked as a CA.

use std::sync::{Arc, Mutex};

use openssl::asn1::Asn1Time;
use openssl::bn::BigNum;
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::x509::extension::{BasicConstraints, ExtendedKeyUsage, SubjectAlternativeName};
use openssl::x509::{X509Builder, X509NameBuilder};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sqlx::sqlite::SqlitePoolOptions;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Duration;
use tokio_rustls::TlsAcceptor;

use super::tests::SERIAL;
use super::*;
use crate::providers::imap::{IdleGauge, ImapProvider};
use crate::providers::traits::MailProvider;

struct Identity {
    certificate: CertificateDer<'static>,
    acceptor: TlsAcceptor,
}

#[allow(deprecated)] // ring provider, see `mail_tls_client_config`
fn identity() -> Identity {
    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_nid(Nid::COMMONNAME, "127.0.0.1")
        .unwrap();
    let name = name.build();
    let mut builder = X509Builder::new().unwrap();
    builder.set_version(2).unwrap();
    let serial = BigNum::from_u32(7).unwrap().to_asn1_integer().unwrap();
    builder.set_serial_number(&serial).unwrap();
    builder.set_subject_name(&name).unwrap();
    builder.set_issuer_name(&name).unwrap();
    builder.set_pubkey(&key).unwrap();
    builder
        .set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    builder
        .set_not_after(&Asn1Time::days_from_now(3650).unwrap())
        .unwrap();
    builder
        .append_extension(BasicConstraints::new().critical().ca().build().unwrap())
        .unwrap();
    builder
        .append_extension(ExtendedKeyUsage::new().server_auth().build().unwrap())
        .unwrap();
    let names = SubjectAlternativeName::new()
        .ip("127.0.0.1")
        .build(&builder.x509v3_context(None, None))
        .unwrap();
    builder.append_extension(names).unwrap();
    builder.sign(&key, MessageDigest::sha256()).unwrap();

    let certificate = CertificateDer::from(builder.build().to_der().unwrap());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![certificate.clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            key.private_key_to_pkcs8().unwrap(),
        )),
    )
    .unwrap();
    Identity {
        certificate,
        acceptor: TlsAcceptor::from(Arc::new(config)),
    }
}

/// The commands a fake server received after the TLS handshake.
type Log = Arc<Mutex<Vec<String>>>;

async fn line<S: AsyncRead + Unpin>(reader: &mut BufReader<S>) -> Option<String> {
    let mut line = String::new();
    match reader.read_line(&mut line).await {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end().to_string()),
    }
}

async fn say<S: AsyncWrite + Unpin>(stream: &mut S, text: &str) {
    let _ = stream.write_all(text.as_bytes()).await;
    let _ = stream.flush().await;
}

/// A STARTTLS IMAP server that accepts any login. Returns its port.
async fn imap_server(identity: &Identity) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = identity.acceptor.clone();
    let log = Log::default();
    let received = log.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(imap_connection(tcp, acceptor.clone(), received.clone()));
        }
    });
    (port, log)
}

async fn imap_connection(tcp: TcpStream, acceptor: TlsAcceptor, log: Log) {
    let mut plain = BufReader::new(tcp);
    say(&mut plain, "* OK ready\r\n").await;
    let Some(starttls) = line(&mut plain).await else {
        return;
    };
    let tag = starttls.split(' ').next().unwrap_or_default();
    say(&mut plain, &format!("{tag} OK begin TLS\r\n")).await;
    let Ok(tls) = acceptor.accept(plain.into_inner()).await else {
        return;
    };
    let mut tls = BufReader::new(tls);
    let mut idling = String::new();
    while let Some(command) = line(&mut tls).await {
        let (tag, rest) = command.split_once(' ').unwrap_or((&command, ""));
        let verb = rest.split(' ').next().unwrap_or_default().to_string();
        log.lock().unwrap().push(match verb.as_str() {
            "" => tag.to_string(),
            verb => verb.to_string(),
        });
        let reply = match verb.as_str() {
            "" => format!("{idling} OK idle done\r\n"),
            "CAPABILITY" => {
                format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK done\r\n")
            }
            "SELECT" => format!("* 0 EXISTS\r\n* OK [UIDVALIDITY 1] ok\r\n{tag} OK done\r\n"),
            "IDLE" => {
                idling = tag.to_string();
                "+ idling\r\n".to_string()
            }
            "LOGOUT" => format!("* BYE\r\n{tag} OK bye\r\n"),
            _ => format!("{tag} OK done\r\n"),
        };
        say(&mut tls, &reply).await;
    }
}

/// A STARTTLS submission server that accepts any login. Returns its port.
async fn smtp_server(identity: &Identity) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = identity.acceptor.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut plain = BufReader::new(tcp);
                say(&mut plain, "220 ready\r\n").await;
                line(&mut plain).await;
                say(&mut plain, "250-local\r\n250 STARTTLS\r\n").await;
                line(&mut plain).await;
                say(&mut plain, "220 go\r\n").await;
                let Ok(tls) = acceptor.accept(plain.into_inner()).await else {
                    return;
                };
                let mut tls = BufReader::new(tls);
                while let Some(command) = line(&mut tls).await {
                    let reply = match command.split(' ').next().unwrap_or_default() {
                        "EHLO" => "250-local\r\n250 AUTH PLAIN\r\n",
                        "AUTH" => "235 ok\r\n",
                        "QUIT" => "221 bye\r\n",
                        _ => "250 ok\r\n",
                    };
                    say(&mut tls, reply).await;
                }
            });
        }
    });
    port
}

fn provider(login: &str, imap_port: u16, smtp_port: u16) -> ImapProvider {
    let config = serde_json::json!({
        "imap": {"host": "127.0.0.1", "port": imap_port, "security": "starttls",
                 "username": login, "password": "secret"},
        "smtp": {"host": "127.0.0.1", "port": smtp_port, "security": "starttls"},
    });
    ImapProvider::from_account_config(&config.to_string(), login).unwrap()
}

async fn pool_with_account(account_id: &str) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES (?, 'Bridge', 'me@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
    )
    .bind(account_id)
    .execute(&pool)
    .await
    .unwrap();
    pool
}

fn params(error: &str) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_str(error).expect(error);
    assert_eq!(value["key"], REJECTION_KEY);
    value["params"].clone()
}

// `refresh` replaces the process-wide pins with one database's, so these take
// turns with each other and with the exception tests.

#[tokio::test]
async fn a_local_certificate_connects_once_pinned_and_a_changed_one_is_refused() {
    let _turn = SERIAL.lock().await;
    let login = "pin-roundtrip@example.test";
    let pool = pool_with_account("pinned").await;
    let first = identity();
    let (port, _) = imap_server(&first).await;
    let smtp_port = smtp_server(&first).await;
    let mail = provider(login, port, smtp_port);

    let refused = mail
        .sync_folders()
        .await
        .expect_err("untrusted")
        .to_string();
    let rejection = params(&refused);
    assert_eq!(rejection["pinAllowed"], true);
    assert_eq!(rejection["login"], login);
    assert_eq!(rejection["port"], port.to_string());
    let shown = rejection["fingerprint"].as_str().unwrap();
    assert_eq!(shown, fingerprint(first.certificate.as_ref()));
    // SMTP refuses it the same way and says so with the same key.
    let smtp_refused = mail.test_smtp_connection().await.expect_err("untrusted");
    assert_eq!(params(&smtp_refused)["port"], smtp_port.to_string());

    // A fingerprint the server did not present is not pinned.
    assert_eq!(
        pin(&pool, Some("pinned"), "127.0.0.1", port, login, "AB:CD").await,
        Err(GrantError::CertificateChanged)
    );
    pin(&pool, Some("pinned"), "127.0.0.1", port, login, shown)
        .await
        .unwrap();
    mail.sync_folders().await.expect("pinned certificate");
    // The pin is per port: SMTP still asks until it is pinned too.
    mail.test_smtp_connection().await.expect_err("other port");
    pin(&pool, Some("pinned"), "127.0.0.1", smtp_port, login, shown)
        .await
        .unwrap();
    mail.test_smtp_connection().await.expect("pinned for SMTP");

    // The same port now presents another certificate.
    let second = identity();
    let (changed_port, _) = imap_server(&second).await;
    TlsExceptionRepository::new(&pool)
        .upsert_pin(&TlsPinRecord {
            account_id: "pinned".into(),
            host: "127.0.0.1".into(),
            port: changed_port,
            login: login.into(),
            fingerprint: shown.into(),
            created_at: timestamp(Utc::now()),
        })
        .await
        .unwrap();
    refresh(&pool).await.unwrap();
    let changed = provider(login, changed_port, smtp_port)
        .sync_folders()
        .await
        .expect_err("changed certificate")
        .to_string();
    assert_eq!(params(&changed)["reason"], "pinChanged");
    assert_eq!(params(&changed)["pinAllowed"], true);

    // Pinning the new one replaces the old.
    let renewed = params(&changed)["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    pin(
        &pool,
        Some("pinned"),
        "127.0.0.1",
        changed_port,
        login,
        &renewed,
    )
    .await
    .unwrap();
    provider(login, changed_port, smtp_port)
        .sync_folders()
        .await
        .expect("re-pinned");

    assert!(unpin(&pool, "pinned", "127.0.0.1", port).await.unwrap());
    mail.sync_folders().await.expect_err("unpinned");
}

#[tokio::test]
async fn a_pin_confirmed_during_setup_is_stored_with_the_new_account_only() {
    let _turn = SERIAL.lock().await;
    let login = "pin-setup@example.test";
    let pool = pool_with_account("new").await;
    let server = identity();
    let (port, _) = imap_server(&server).await;
    let mail = provider(login, port, 1);
    let refused = mail
        .sync_folders()
        .await
        .expect_err("untrusted")
        .to_string();
    let shown = params(&refused)["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();

    pin(&pool, None, "127.0.0.1", port, login, &shown)
        .await
        .unwrap();
    mail.sync_folders().await.expect("pending pin applies");
    // Another login on the same server did not confirm anything.
    provider("somebody-else@example.test", port, 1)
        .sync_folders()
        .await
        .expect_err("another login");
    let stored = |pool: SqlitePool| async move {
        TlsExceptionRepository::new(&pool)
            .list_pins()
            .await
            .unwrap()
    };
    assert!(stored(pool.clone()).await.is_empty());

    adopt_pins(&pool, "new", &[("127.0.0.1".into(), port, login.into())])
        .await
        .unwrap();
    assert_eq!(stored(pool.clone()).await[0].fingerprint, shown);
    sqlx::query("DELETE FROM accounts WHERE id = 'new'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        stored(pool.clone()).await.is_empty(),
        "goes with the account"
    );
}

#[tokio::test]
async fn a_remote_host_is_never_pinned() {
    let pool = pool_with_account("remote").await;
    assert_eq!(
        pin(&pool, Some("remote"), "mail.example.test", 993, "me", "AB").await,
        Err(GrantError::NotAllowed)
    );
}

#[tokio::test]
async fn shutting_idle_down_logs_out_before_the_connection_counts_as_closed() {
    let _turn = SERIAL.lock().await;
    let login = "pin-idle@example.test";
    let pool = pool_with_account("idle").await;
    let server = identity();
    let (port, log) = imap_server(&server).await;
    let mut mail = provider(login, port, 1);
    let refused = mail
        .sync_folders()
        .await
        .expect_err("untrusted")
        .to_string();
    let shown = params(&refused)["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    pin(&pool, Some("idle"), "127.0.0.1", port, login, &shown)
        .await
        .unwrap();

    let gauge = IdleGauge::default();
    mail.track_idle(gauge.clone());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let idle = tokio::spawn(async move {
        mail.idle_until_shutdown("INBOX", Arc::new(|_| {}), stopped)
            .await
    });
    let received = |verb: &'static str| log.lock().unwrap().iter().any(|line| line == verb);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !received("IDLE") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("IDLE issued");
    assert!(!gauge.is_idle());

    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), idle)
        .await
        .expect("done within the quit budget")
        .unwrap()
        .unwrap();
    assert!(received("DONE") && received("LOGOUT"));
    assert!(gauge.is_idle());
}
