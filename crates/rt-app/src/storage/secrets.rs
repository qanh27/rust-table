//! Connection secrets: the macOS Keychain through `keyring-core`
//! (generic password items, service `rust-table`, account = connection id,
//! plus `/ssh` for the SSH password or key passphrase), and "ask every time"
//! secrets kept in memory for the app session only. Read at connect, never
//! at startup (each read may show the Keychain's "allow" prompt).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use keyring_core::{CredentialStore, Entry};
use rt_core::{ConnectionConfig, ConnectionId, DbError, Secret, SecretRef, SshError};
use rt_service::{SecretFor, SecretSource};

pub const SERVICE: &str = "rust-table";

/// Asks the user for an "ask every time" secret; `None` means cancelled.
/// Called on a service thread, so it may block until the user answers.
pub trait Prompt: Send + Sync {
    fn ask(&self, cfg: &ConnectionConfig, which: SecretFor) -> Option<Secret>;
}

pub struct Secrets {
    store: Arc<CredentialStore>,
    service: String,
    prompt: Arc<dyn Prompt>,
    asked: Mutex<HashMap<(ConnectionId, SecretFor), Secret>>,
    /// Typed for a Test, not saved: used first, until forgotten.
    held: Mutex<HashMap<(ConnectionId, SecretFor), Secret>>,
}

impl Secrets {
    /// The login Keychain.
    pub fn keychain(service: &str, prompt: Arc<dyn Prompt>) -> Result<Self, DbError> {
        let store = apple_native_keyring_store::keychain::Store::new().map_err(keychain_error)?;
        Ok(Self::with_store(store, service, prompt))
    }

    pub fn with_store(store: Arc<CredentialStore>, service: &str, prompt: Arc<dyn Prompt>) -> Self {
        Secrets {
            store,
            service: service.to_string(),
            prompt,
            asked: Mutex::new(HashMap::new()),
            held: Mutex::new(HashMap::new()),
        }
    }

    /// Saves a secret for a connection whose `SecretRef` is `Keychain`.
    pub fn save(&self, id: ConnectionId, which: SecretFor, secret: &Secret) -> Result<(), DbError> {
        self.entry(id, which)?
            .set_password(secret.expose())
            .map_err(keychain_error)
    }

    /// Removes both of a connection's Keychain items and anything asked for
    /// it (when the profile is deleted). Missing items are fine.
    pub fn delete(&self, id: ConnectionId) -> Result<(), DbError> {
        self.forget(id);
        // Both tried, whatever the first does: a failure leaves no item
        // behind that the other removal could have taken. The first error
        // is the one reported.
        let db = self.remove(id, SecretFor::Database);
        let ssh = self.remove(id, SecretFor::Ssh);
        db.and(ssh)
    }

    /// Removes one Keychain item: one the connection no longer keeps there
    /// (now asked every time, or no SSH login). Missing is fine.
    pub fn remove(&self, id: ConnectionId, which: SecretFor) -> Result<(), DbError> {
        match self.entry(id, which)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }

    /// Copies the saved Keychain items of `from` to `to` (Duplicate). Secrets
    /// asked for `from` stay with it.
    pub fn copy(&self, from: ConnectionId, to: ConnectionId) -> Result<(), DbError> {
        for which in [SecretFor::Database, SecretFor::Ssh] {
            match self.entry(from, which)?.get_password() {
                Ok(p) => self
                    .entry(to, which)?
                    .set_password(&p)
                    .map_err(keychain_error)?,
                Err(keyring_core::Error::NoEntry) => {}
                Err(e) => return Err(keychain_error(e)),
            }
        }
        Ok(())
    }

    /// Uses `secret` for the connection whatever its storage, until
    /// [`Secrets::forget`] (Test with a password typed but not saved yet).
    pub fn hold(&self, id: ConnectionId, which: SecretFor, secret: Secret) {
        if let Ok(mut held) = self.held.lock() {
            held.insert((id, which), secret);
        }
    }

    /// Drops what [`Secrets::hold`] kept for the connection.
    pub fn unhold(&self, id: ConnectionId) {
        if let Ok(mut held) = self.held.lock() {
            held.retain(|(c, _), _| *c != id);
        }
    }

    /// After a connect failed: when the server or the SSH host refused the
    /// credentials, drops the ones asked for this connection, so the next
    /// try asks again rather than sending the same wrong password.
    pub fn after_failed_connect(&self, id: ConnectionId, e: &DbError) {
        if matches!(e, DbError::Auth | DbError::Ssh(SshError::Auth)) {
            self.forget(id);
        }
    }

    /// Drops the asked and held secrets of a connection: after a refused
    /// login, a save, or a delete.
    pub fn forget(&self, id: ConnectionId) {
        if let Ok(mut asked) = self.asked.lock() {
            asked.retain(|(c, _), _| *c != id);
        }
        self.unhold(id);
    }

    fn entry(&self, id: ConnectionId, which: SecretFor) -> Result<Entry, DbError> {
        let account = match which {
            SecretFor::Database => id.0.to_string(),
            SecretFor::Ssh => format!("{}/ssh", id.0),
        };
        Entry::new_in_store(&self.store, &self.service, &account).map_err(keychain_error)
    }
}

impl SecretSource for Secrets {
    fn secret(&self, cfg: &ConnectionConfig, which: SecretFor) -> Result<Option<Secret>, DbError> {
        let how = match which {
            SecretFor::Database => cfg.secret,
            SecretFor::Ssh => cfg.ssh.as_ref().map(|s| s.secret).unwrap_or_default(),
        };
        if let Some(s) = self
            .held
            .lock()
            .ok()
            .and_then(|h| h.get(&(cfg.id, which)).cloned())
        {
            return Ok(Some(s));
        }
        match how {
            SecretRef::None => Ok(None),
            SecretRef::Keychain => match self.entry(cfg.id, which)?.get_password() {
                Ok(p) => Ok(Some(Secret::new(p))),
                // Never saved: connect without one; the server says what's missing.
                Err(keyring_core::Error::NoEntry) => Ok(None),
                Err(e) => Err(keychain_error(e)),
            },
            SecretRef::AskEveryTime => {
                let key = (cfg.id, which);
                if let Some(s) = self.asked.lock().ok().and_then(|a| a.get(&key).cloned()) {
                    return Ok(Some(s));
                }
                let secret = self.prompt.ask(cfg, which).ok_or(DbError::Cancelled)?;
                if let Ok(mut asked) = self.asked.lock() {
                    asked.insert(key, secret.clone());
                }
                Ok(Some(secret))
            }
        }
    }
}

/// Keychain failures without anything the item held.
fn keychain_error(e: keyring_core::Error) -> DbError {
    let message = match e {
        keyring_core::Error::NoStorageAccess(_) => {
            "the Keychain is locked or access was refused".to_string()
        }
        keyring_core::Error::PlatformFailure(p) => format!("the Keychain failed: {p}"),
        keyring_core::Error::BadEncoding(_) => "the Keychain item isn't text".to_string(),
        _ => "the Keychain failed".to_string(),
    };
    DbError::other(message)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::{AtomicUsize, Ordering};

    use rt_core::{Endpoint, Engine, SshAuth, SshConfig};

    use super::*;

    struct Answer {
        with: Option<&'static str>,
        asked: AtomicUsize,
    }

    impl Prompt for Answer {
        fn ask(&self, _: &ConnectionConfig, _: SecretFor) -> Option<Secret> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.with.map(Secret::new)
        }
    }

    fn answer(with: Option<&'static str>) -> Arc<Answer> {
        Arc::new(Answer {
            with,
            asked: AtomicUsize::new(0),
        })
    }

    fn cfg(db: SecretRef, ssh: SecretRef) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "t".into(),
            group: None,
            engine: Engine::Postgres,
            env: Default::default(),
            safe_mode: Default::default(),
            endpoint: Endpoint::Tcp {
                host: "localhost".into(),
                port: 5432,
            },
            user: None,
            database: None,
            secret: db,
            tls: Default::default(),
            ssh: Some(SshConfig {
                host: "bastion".into(),
                port: 22,
                user: "ops".into(),
                auth: SshAuth::Password,
                secret: ssh,
                use_system_ssh: false,
            }),
            startup_sql: None,
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    fn mock(prompt: Arc<Answer>) -> Secrets {
        Secrets::with_store(keyring_core::mock::Store::new().unwrap(), "rt-test", prompt)
    }

    #[test]
    fn keychain_items_per_secret() {
        let s = mock(answer(None));
        let c = cfg(SecretRef::Keychain, SecretRef::Keychain);
        // Never saved: none, not an error.
        assert_eq!(s.secret(&c, SecretFor::Database).unwrap(), None);
        s.save(c.id, SecretFor::Database, &Secret::new("db pw"))
            .unwrap();
        s.save(c.id, SecretFor::Ssh, &Secret::new("ssh pw"))
            .unwrap();
        assert_eq!(
            s.secret(&c, SecretFor::Database).unwrap(),
            Some(Secret::new("db pw"))
        );
        assert_eq!(
            s.secret(&c, SecretFor::Ssh).unwrap(),
            Some(Secret::new("ssh pw"))
        );
        // Another connection doesn't see them.
        let other = cfg(SecretRef::Keychain, SecretRef::Keychain);
        assert_eq!(s.secret(&other, SecretFor::Database).unwrap(), None);
        // Deleting the profile removes both; deleting again is fine.
        s.delete(c.id).unwrap();
        assert_eq!(s.secret(&c, SecretFor::Database).unwrap(), None);
        assert_eq!(s.secret(&c, SecretFor::Ssh).unwrap(), None);
        s.delete(c.id).unwrap();
        // SecretRef::None never reads.
        s.save(c.id, SecretFor::Database, &Secret::new("x"))
            .unwrap();
        let none = ConnectionConfig {
            secret: SecretRef::None,
            ..c.clone()
        };
        assert_eq!(s.secret(&none, SecretFor::Database).unwrap(), None);
    }

    #[test]
    fn held_for_a_test_until_forgotten() {
        let s = mock(answer(None));
        let c = cfg(SecretRef::None, SecretRef::AskEveryTime);
        s.hold(c.id, SecretFor::Database, Secret::new("typed"));
        s.hold(c.id, SecretFor::Ssh, Secret::new("typed ssh"));
        assert_eq!(
            s.secret(&c, SecretFor::Database).unwrap(),
            Some(Secret::new("typed"))
        );
        assert_eq!(
            s.secret(&c, SecretFor::Ssh).unwrap(),
            Some(Secret::new("typed ssh"))
        );
        s.unhold(c.id);
        assert_eq!(s.secret(&c, SecretFor::Database).unwrap(), None);
        // Asked again, and the prompt is dismissed.
        assert_eq!(s.secret(&c, SecretFor::Ssh), Err(DbError::Cancelled));
    }

    #[test]
    fn copied_for_a_duplicate() {
        let s = mock(answer(None));
        let a = cfg(SecretRef::Keychain, SecretRef::Keychain);
        let mut b = a.clone();
        b.id = ConnectionId::new();
        s.save(a.id, SecretFor::Ssh, &Secret::new("ssh pw"))
            .unwrap();
        s.copy(a.id, b.id).unwrap();
        assert_eq!(s.secret(&b, SecretFor::Database).unwrap(), None);
        assert_eq!(
            s.secret(&b, SecretFor::Ssh).unwrap(),
            Some(Secret::new("ssh pw"))
        );
        // Independent items: deleting the copy keeps the original.
        s.delete(b.id).unwrap();
        assert_eq!(
            s.secret(&a, SecretFor::Ssh).unwrap(),
            Some(Secret::new("ssh pw"))
        );
    }

    #[test]
    fn asked_again_only_after_refused_credentials() {
        let prompt = answer(Some("typed"));
        let s = mock(prompt.clone());
        let c = cfg(SecretRef::AskEveryTime, SecretRef::AskEveryTime);
        let ask = |s: &Secrets| s.secret(&c, SecretFor::Database).unwrap();
        ask(&s);
        // Not a login problem: the typed password stays.
        s.after_failed_connect(c.id, &DbError::Timeout);
        ask(&s);
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 1);
        // Refused by the server, then by the SSH host: asked again each time.
        s.after_failed_connect(c.id, &DbError::Auth);
        ask(&s);
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 2);
        s.after_failed_connect(c.id, &DbError::Ssh(SshError::Auth));
        ask(&s);
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn asked_once_per_session_until_forgotten() {
        let prompt = answer(Some("typed"));
        let s = mock(prompt.clone());
        let c = cfg(SecretRef::AskEveryTime, SecretRef::AskEveryTime);
        for _ in 0..3 {
            assert_eq!(
                s.secret(&c, SecretFor::Database).unwrap(),
                Some(Secret::new("typed"))
            );
        }
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 1);
        // The SSH secret is asked separately.
        s.secret(&c, SecretFor::Ssh).unwrap();
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 2);
        // Nothing goes to the Keychain.
        let keychain = ConnectionConfig {
            secret: SecretRef::Keychain,
            ..c.clone()
        };
        assert_eq!(s.secret(&keychain, SecretFor::Database).unwrap(), None);
        s.forget(c.id);
        s.secret(&c, SecretFor::Database).unwrap();
        assert_eq!(prompt.asked.load(Ordering::SeqCst), 3);
        // Cancelled.
        let s = mock(answer(None));
        assert_eq!(s.secret(&c, SecretFor::Database), Err(DbError::Cancelled));
    }

    const CHILD: &str = "RT_KEYCHAIN_CHILD";

    struct Never;
    impl Prompt for Never {
        fn ask(&self, _: &ConnectionConfig, _: SecretFor) -> Option<Secret> {
            None
        }
    }

    /// The real Keychain: saved here, read by a second process (this test
    /// binary again, running `keychain_child`), then deleted. Opt in with
    /// `RT_TEST_KEYCHAIN=1` (it writes a `rust-table-test` item briefly).
    #[test]
    fn keychain_across_processes() {
        if std::env::var_os("RT_TEST_KEYCHAIN").is_none() {
            return;
        }
        let s = Secrets::keychain("rust-table-test", Arc::new(Never)).unwrap();
        let c = cfg(SecretRef::Keychain, SecretRef::None);
        s.save(
            c.id,
            SecretFor::Database,
            &Secret::new("s3cret ünïcode & spaces"),
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "storage::secrets::tests::keychain_child",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, c.id.0.to_string())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        // The item, as Keychain Access sees it (no `-w`: the password isn't printed).
        let listed = || {
            std::process::Command::new("security")
                .args(["find-generic-password", "-s", "rust-table-test", "-a"])
                .arg(c.id.0.to_string())
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(listed(), "the Keychain item isn't there");
        s.delete(c.id).unwrap();
        assert!(stdout.contains("CHILD READ OK"), "{stdout}");
        assert_eq!(s.secret(&c, SecretFor::Database).unwrap(), None);
        assert!(!listed(), "the Keychain item is still there");
    }

    #[test]
    fn keychain_child() {
        let Some(id) = std::env::var_os(CHILD) else {
            return;
        };
        let s = Secrets::keychain("rust-table-test", Arc::new(Never)).unwrap();
        let mut c = cfg(SecretRef::Keychain, SecretRef::None);
        c.id = ConnectionId(id.to_str().unwrap().parse().unwrap());
        let read = s.secret(&c, SecretFor::Database).unwrap();
        if read == Some(Secret::new("s3cret ünïcode & spaces")) {
            println!("CHILD READ OK pid {}", std::process::id());
        }
    }

    /// A Keychain error removing one item still removes
    /// the other, and the error is reported.
    #[test]
    fn a_failed_removal_still_removes_the_other() {
        let s = mock(answer(None));
        let c = cfg(SecretRef::Keychain, SecretRef::Keychain);
        s.save(c.id, SecretFor::Database, &Secret::new("db pw"))
            .unwrap();
        s.save(c.id, SecretFor::Ssh, &Secret::new("ssh pw"))
            .unwrap();
        let entry = s.entry(c.id, SecretFor::Database).unwrap();
        let cred: &keyring_core::mock::Cred = entry.as_any().downcast_ref().unwrap();
        cred.set_error(keyring_core::Error::NoStorageAccess("locked".into()));
        assert!(s.delete(c.id).is_err(), "the error is reported");
        assert_eq!(
            s.secret(&c, SecretFor::Ssh).unwrap(),
            None,
            "the other is gone"
        );
    }
}
