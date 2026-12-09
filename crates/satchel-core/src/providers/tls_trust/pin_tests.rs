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
use crate::accounts::AccountConfig;
use crate::providers::imap::{IdleGauge, ImapProvider};
use crate::providers::traits::{MailProvider, MessageRef};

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
            "UID" => format!("* 1 FETCH (UID 5 BODY[] {{5}}\r\nhello)\r\n{tag} OK done\r\n"),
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

const LOGIN: &str = "me@example.test";

fn account(id: &str) -> Option<PinOwner> {
    Some(PinOwner::Account(id.to_string()))
}

fn setup(id: &str) -> Option<PinOwner> {
    Some(PinOwner::Setup(id.to_string()))
}

fn provider(owner: Option<PinOwner>, imap_port: u16, smtp_port: u16) -> ImapProvider {
    let config = serde_json::json!({
        "imap": {"host": "127.0.0.1", "port": imap_port, "security": "starttls",
                 "username": LOGIN, "password": "secret"},
        "smtp": {"host": "127.0.0.1", "port": smtp_port, "security": "starttls"},
    });
    let config = AccountConfig::from_plaintext(config.to_string()).owned_by(owner);
    ImapProvider::from_account_config(&config, LOGIN).unwrap()
}

/// An empty database holding these accounts, its (no) pins loaded.
async fn pool_with_accounts(account_ids: &[&str]) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    for account_id in account_ids {
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES (?, 'Bridge', ?, 'imap', '{}', '', '2026-01-01', '2026-01-01')",
        )
        .bind(account_id)
        .bind(format!("{account_id}@example.test"))
        .execute(&pool)
        .await
        .unwrap();
    }
    refresh(&pool).await.unwrap();
    pool
}

fn params(error: &str) -> serde_json::Value {
    let value: serde_json::Value = serde_json::from_str(error).expect(error);
    assert_eq!(value["key"], REJECTION_KEY);
    value["params"].clone()
}

async fn refused(mail: &ImapProvider) -> serde_json::Value {
    params(&mail.sync_folders().await.expect_err("refused").to_string())
}

fn shown(rejection: &serde_json::Value) -> String {
    rejection["fingerprint"].as_str().unwrap().to_string()
}

fn refusal_id(rejection: &serde_json::Value) -> String {
    rejection["refusalId"].as_str().unwrap().to_string()
}

/// Confirms what a refusal showed, as the dialog does.
async fn confirm(
    pool: &SqlitePool,
    endpoint: &Endpoint,
    rejection: &serde_json::Value,
) -> Result<CertificatePin, GrantError> {
    pin(pool, endpoint, &shown(rejection), &refusal_id(rejection)).await
}

/// What `create_email_adopting_pins` does around the account row.
async fn adopt_pins(
    pool: &SqlitePool,
    setup_id: &str,
    account_id: &str,
    endpoints: &[(MailProtocol, String, u16)],
) -> Result<(), GrantError> {
    let mut transaction = pool.begin().await.map_err(persistence)?;
    let adopted = store_adopted_pins(&mut transaction, setup_id, account_id, endpoints).await?;
    transaction.commit().await.map_err(persistence)?;
    adopted.publish();
    Ok(())
}

fn imap(owner: Option<PinOwner>, port: u16) -> Endpoint {
    Endpoint::new(owner, MailProtocol::Imap, "127.0.0.1", port)
}

fn smtp(owner: Option<PinOwner>, port: u16) -> Endpoint {
    Endpoint::new(owner, MailProtocol::Smtp, "127.0.0.1", port)
}

// `refresh` replaces the process-wide pins with one database's, so these take
// turns with each other and with the exception tests.

#[tokio::test]
async fn a_local_certificate_connects_once_pinned_and_a_changed_one_is_refused() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["pinned"]).await;
    let first = identity();
    let (port, _) = imap_server(&first).await;
    let smtp_port = smtp_server(&first).await;
    let mail = provider(account("pinned"), port, smtp_port);
    let endpoint = imap(account("pinned"), port);

    let rejection = refused(&mail).await;
    assert_eq!(rejection["pinAllowed"], true);
    assert_eq!(rejection["protocol"], "imap");
    assert_eq!(rejection["port"], port.to_string());
    let confirmed = shown(&rejection);
    assert_eq!(confirmed, fingerprint(first.certificate.as_ref()));
    // SMTP refuses it the same way and says so with the same key.
    let smtp_refused = params(&mail.test_smtp_connection().await.expect_err("untrusted"));
    assert_eq!(smtp_refused["protocol"], "smtp");

    // A fingerprint the server did not present is not pinned.
    let id = refusal_id(&rejection);
    assert_eq!(
        pin(&pool, &endpoint, "AB:CD", &id).await,
        Err(GrantError::CertificateChanged)
    );
    // Nor is a refusal that was never shown.
    assert_eq!(
        pin(&pool, &endpoint, &confirmed, "made-up").await,
        Err(GrantError::NoRejection)
    );
    confirm(&pool, &endpoint, &rejection).await.unwrap();
    // The confirmation answered one refusal and is used up.
    assert_eq!(
        confirm(&pool, &endpoint, &rejection).await,
        Err(GrantError::NoRejection)
    );
    mail.sync_folders().await.expect("pinned certificate");
    // The other server needs its own confirmation.
    mail.test_smtp_connection().await.expect_err("other server");
    confirm(&pool, &smtp(account("pinned"), smtp_port), &smtp_refused)
        .await
        .unwrap();
    mail.test_smtp_connection().await.expect("pinned for SMTP");

    // The same port now presents another certificate.
    let second = identity();
    let (changed_port, _) = imap_server(&second).await;
    TlsExceptionRepository::new(&pool)
        .upsert_pin(&TlsPinRecord {
            account_id: "pinned".into(),
            protocol: "imap".into(),
            host: "127.0.0.1".into(),
            port: changed_port,
            fingerprint: confirmed.clone(),
            created_at: timestamp(Utc::now()),
        })
        .await
        .unwrap();
    refresh(&pool).await.unwrap();
    let moved = provider(account("pinned"), changed_port, smtp_port);
    let changed = refused(&moved).await;
    assert_eq!(changed["reason"], "pinChanged");
    assert_eq!(changed["pinAllowed"], true);

    // Pinning the new one replaces the old; undo brings the old one back.
    let renewed = shown(&changed);
    let changed_endpoint = imap(account("pinned"), changed_port);
    confirm(&pool, &changed_endpoint, &changed).await.unwrap();
    moved.sync_folders().await.expect("re-pinned");
    assert!(!undo_pin(&pool, &changed_endpoint, &confirmed)
        .await
        .unwrap());
    assert!(undo_pin(&pool, &changed_endpoint, &renewed).await.unwrap());
    let after_undo = refused(&moved).await;
    assert_eq!(after_undo["reason"], "pinChanged");
    // Replaying the confirmation that was just undone grants nothing.
    assert_eq!(
        confirm(&pool, &changed_endpoint, &changed).await,
        Err(GrantError::NoRejection)
    );
    assert_ne!(refusal_id(&after_undo), refusal_id(&changed));
    moved.sync_folders().await.expect_err("still refused");

    assert!(unpin(&pool, &endpoint).await.unwrap());
    mail.sync_folders().await.expect_err("unpinned");
}

#[tokio::test]
async fn accounts_sharing_a_login_do_not_share_pins() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["first", "second"]).await;
    let server = identity();
    let (port, _) = imap_server(&server).await;
    let first = provider(account("first"), port, 1);
    let second = provider(account("second"), port, 1);

    let rejection = refused(&first).await;
    // The refusal belongs to the account that met it.
    assert_eq!(
        confirm(&pool, &imap(account("second"), port), &rejection).await,
        Err(GrantError::NoRejection)
    );
    confirm(&pool, &imap(account("first"), port), &rejection)
        .await
        .unwrap();
    first.sync_folders().await.expect("its own pin");
    second.sync_folders().await.expect_err("not its pin");
    // Nor does a connection that belongs to nobody.
    assert_eq!(refused(&provider(None, port, 1)).await["pinAllowed"], false);
}

/// A session one account opened and pooled is not another account's, even on
/// the same server with the same login.
#[tokio::test]
async fn a_pooled_read_session_stays_with_the_account_that_trusted_it() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["reader", "intruder"]).await;
    let server = identity();
    let (port, log) = imap_server(&server).await;
    let reader = provider(account("reader"), port, 1);
    let intruder = provider(account("intruder"), port, 1);
    let message = MessageRef {
        remote_id: "5".into(),
        source_folder: Some("INBOX".into()),
        source_uidvalidity: Some(1),
    };

    let rejection = refused(&reader).await;
    confirm(&pool, &imap(account("reader"), port), &rejection)
        .await
        .unwrap();
    assert_eq!(reader.fetch_raw_message(&message).await.unwrap(), b"hello");
    // The first read left its session in the pool.
    assert_eq!(reader.fetch_raw_message(&message).await.unwrap(), b"hello");
    let logins = || log.lock().unwrap().iter().filter(|v| *v == "LOGIN").count();
    assert_eq!(logins(), 1, "the second read reused the pooled session");

    let error = intruder
        .fetch_raw_message(&message)
        .await
        .expect_err("not its pin");
    assert!(error.contains(REJECTION_KEY), "{error}");
    assert_eq!(logins(), 1, "it did not borrow the other account's login");
}

#[tokio::test]
async fn a_pin_confirmed_during_setup_is_stored_with_the_new_account_only() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["new"]).await;
    let server = identity();
    let (port, _) = imap_server(&server).await;
    let mail = provider(setup("wizard"), port, 1);
    let rejection = refused(&mail).await;
    let confirmed = shown(&rejection);

    confirm(&pool, &imap(setup("wizard"), port), &rejection)
        .await
        .unwrap();
    mail.sync_folders().await.expect("pending pin applies");
    provider(setup("other"), port, 1)
        .sync_folders()
        .await
        .expect_err("another setup");
    let stored = |pool: SqlitePool| async move {
        TlsExceptionRepository::new(&pool)
            .list_pins()
            .await
            .unwrap()
    };
    assert!(stored(pool.clone()).await.is_empty());

    let endpoints = [(MailProtocol::Imap, "127.0.0.1".to_string(), port)];
    adopt_pins(&pool, "wizard", "new", &endpoints)
        .await
        .unwrap();
    assert_eq!(stored(pool.clone()).await[0].fingerprint, confirmed);
    provider(account("new"), port, 1)
        .sync_folders()
        .await
        .expect("adopted");
    // The setup is over: its pins are gone from memory.
    mail.sync_folders().await.expect_err("setup ended");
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
async fn a_cancelled_setup_leaves_nothing_behind() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["later"]).await;
    let server = identity();
    let (port, _) = imap_server(&server).await;
    let mail = provider(setup("cancelled"), port, 1);
    let rejection = refused(&mail).await;
    confirm(&pool, &imap(setup("cancelled"), port), &rejection)
        .await
        .unwrap();

    discard_setup("cancelled");
    mail.sync_folders().await.expect_err("discarded");
    let endpoints = [(MailProtocol::Imap, "127.0.0.1".to_string(), port)];
    adopt_pins(&pool, "cancelled", "later", &endpoints)
        .await
        .unwrap();
    assert!(TlsExceptionRepository::new(&pool)
        .list_pins()
        .await
        .unwrap()
        .is_empty());
}

/// Adopting a setup's pin over an account's older pin for the same endpoint:
/// the old certificate stops working at once, not at the next refresh.
#[tokio::test]
async fn an_adopted_pin_replaces_the_old_one_in_memory() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["renewed"]).await;
    let (old, new) = (identity(), identity());
    TlsExceptionRepository::new(&pool)
        .upsert_pin(&TlsPinRecord {
            account_id: "renewed".into(),
            protocol: "imap".into(),
            host: "127.0.0.1".into(),
            port: 1143,
            fingerprint: fingerprint(old.certificate.as_ref()),
            created_at: timestamp(Utc::now()),
        })
        .await
        .unwrap();
    refresh(&pool).await.unwrap();
    handshake(&old, account("renewed"), "127.0.0.1", "127.0.0.1").expect("pinned");

    let refusal = handshake(&new, setup("again"), "127.0.0.1", "127.0.0.1").expect_err("new");
    pin(
        &pool,
        &Endpoint::new(setup("again"), MailProtocol::Imap, "127.0.0.1", 1143),
        &fingerprint(new.certificate.as_ref()),
        &refusal.refusal_id,
    )
    .await
    .unwrap();
    let endpoints = [(MailProtocol::Imap, "127.0.0.1".to_string(), 1143)];
    adopt_pins(&pool, "again", "renewed", &endpoints)
        .await
        .unwrap();

    let refused = handshake(&old, account("renewed"), "127.0.0.1", "127.0.0.1")
        .expect_err("the previous certificate is refused at once");
    assert_eq!(refused.reason, RejectionReason::PinChanged);
    handshake(&new, account("renewed"), "127.0.0.1", "127.0.0.1").expect("the adopted one");
}

/// A row the code cannot make sense of must not switch the check off.
#[tokio::test]
async fn an_unreadable_pin_row_does_not_disable_enforcement() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["damaged"]).await;
    let server = identity();
    let (port, _) = imap_server(&server).await;
    let mail = provider(account("damaged"), port, 1);
    let insert = |protocol: &'static str, created_at: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT OR REPLACE INTO tls_certificate_pins
                     (account_id, protocol, host, port, fingerprint, created_at)
                 VALUES ('damaged', ?, '127.0.0.1', ?, 'AB:CD', ?)",
            )
            .bind(protocol)
            .bind(i64::from(port))
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    // A date nobody can parse still leaves a pin that refuses other certificates.
    insert("imap", "yesterday-ish").await;
    refresh(&pool).await.unwrap();
    assert_eq!(refused(&mail).await["reason"], "pinChanged");

    // A row of a kind this build does not know keeps the local servers closed.
    insert("gopher", "2026-01-01T00:00:00Z").await;
    assert!(refresh(&pool).await.is_err());
    let error = mail.sync_folders().await.expect_err("closed");
    assert!(error.to_string().contains(PINS_NOT_LOADED_KEY), "{error}");

    sqlx::query("DELETE FROM tls_certificate_pins WHERE protocol = 'gopher'")
        .execute(&pool)
        .await
        .unwrap();
    refresh(&pool).await.unwrap();
    assert_eq!(refused(&mail).await["reason"], "pinChanged");
}

#[tokio::test]
async fn a_remote_host_is_never_pinned() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["remote"]).await;
    let remote = Endpoint::new(
        account("remote"),
        MailProtocol::Imap,
        "mail.example.test",
        993,
    );
    assert_eq!(
        pin(&pool, &remote, "AB", "any").await,
        Err(GrantError::NotAllowed)
    );
}

/// What one handshake with `peer` under the name `host` ends in.
fn handshake(
    server: &Identity,
    owner: Option<PinOwner>,
    host: &str,
    peer: &str,
) -> Result<(), Box<CertificateRejection>> {
    let target = TlsTarget {
        protocol: MailProtocol::Imap,
        port: 1143,
        login: LOGIN.into(),
        owner: owner.clone(),
    };
    #[allow(deprecated)] // ring provider, see `mail_tls_client_config`
    let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(rustls::RootCertStore::from_iter(
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
        )),
        Arc::new(rustls::crypto::ring::default_provider()),
    )
    .build()
    .unwrap();
    let verifier = MailCertVerifier::new(webpki, target, Some(peer.parse().unwrap()));
    let name = ServerName::try_from(host.to_string()).unwrap();
    verifier
        .verify_server_cert(&server.certificate, &[], &name, &[], UnixTime::now())
        .map(|_| ())
        .map_err(|_| {
            let endpoint = Endpoint::new(owner, MailProtocol::Imap, host, 1143);
            Box::new(state().rejections[&endpoint].clone())
        })
}

#[tokio::test]
async fn pins_follow_the_peer_address_not_the_name() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["peer"]).await;
    let server = identity();
    let mut last = None;
    for (host, peer) in [
        ("localhost", "::1"),
        ("localhost", "127.0.0.1"),
        ("127.9.9.9", "127.9.9.9"),
        ("localhost", "::ffff:127.0.0.1"),
    ] {
        let rejection = handshake(&server, account("peer"), host, peer).expect_err("untrusted");
        assert!(rejection.pin_allowed, "{host} {peer}");
        last = Some(rejection);
    }
    let confirmed = fingerprint(server.certificate.as_ref());
    let endpoint = Endpoint::new(account("peer"), MailProtocol::Imap, "localhost", 1143);
    let refusal = handshake(&server, account("peer"), "localhost", "127.0.0.1")
        .expect_err("untrusted")
        .refusal_id;
    drop(last);
    pin(&pool, &endpoint, &confirmed, &refusal).await.unwrap();
    assert!(handshake(&server, account("peer"), "localhost", "127.0.0.1").is_ok());

    // `localhost` resolving elsewhere: the pin is not applied, none is offered.
    for peer in ["192.0.2.7", "2001:db8::1", "::ffff:192.0.2.7"] {
        let rejection =
            handshake(&server, account("peer"), "localhost", peer).expect_err("remote peer");
        assert!(!rejection.pin_allowed, "{peer}");
        assert_ne!(rejection.reason, RejectionReason::PinChanged);
        assert_eq!(
            pin(&pool, &endpoint, &confirmed, &rejection.refusal_id).await,
            Err(GrantError::NotAllowed)
        );
    }
}

#[test]
fn unread_pins_are_not_the_same_as_no_pins() {
    let account = Endpoint::new(account("a"), MailProtocol::Imap, "127.0.0.1", 1143);
    let mut state = TrustState::default();
    assert_eq!(check_pins(&state, &account, "AB"), PinCheck::NotLoaded);
    // A setup has no stored pins to wait for.
    let fresh = Endpoint::new(setup("s"), MailProtocol::Imap, "127.0.0.1", 1143);
    assert_eq!(check_pins(&state, &fresh, "AB"), PinCheck::Unpinned);
    state.pins = Some(Vec::new());
    assert_eq!(check_pins(&state, &account, "AB"), PinCheck::Unpinned);

    // The refusal for an unread table reaches the sync error as its own key.
    let error = std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        rustls::Error::General(PINS_NOT_LOADED_KEY.into()),
    );
    assert_eq!(handshake_error(&account, &error), PINS_NOT_LOADED_KEY);
}

#[tokio::test]
async fn a_failed_first_read_of_the_pins_is_retried() {
    let _turn = SERIAL.lock().await;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    // No tables yet, so the first read fails.
    let loading = {
        let pool = pool.clone();
        tokio::spawn(async move { refresh_until_loaded(&pool).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!loading.is_finished());
    crate::db::init(&pool).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), loading)
        .await
        .expect("retried")
        .unwrap();
}

#[tokio::test]
async fn shutting_idle_down_logs_out_before_the_connection_counts_as_closed() {
    let _turn = SERIAL.lock().await;
    let pool = pool_with_accounts(&["idle"]).await;
    let server = identity();
    let (port, log) = imap_server(&server).await;
    let mut mail = provider(account("idle"), port, 1);
    let rejection = refused(&mail).await;
    confirm(&pool, &imap(account("idle"), port), &rejection)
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
