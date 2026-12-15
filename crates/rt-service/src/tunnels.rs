//! One SSH tunnel per connection profile, shared by its sessions. Each open
//! session holds an `Arc` of it; the tunnel closes when the last one drops.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Weak};

use rt_core::{ConnectionConfig, ConnectionId, DbError};
use rt_driver::Tunnel;

/// A profile's tunnel, once one has been opened.
type Slot = Arc<tokio::sync::Mutex<Option<Weak<dyn Tunnel>>>>;

#[derive(Default)]
pub(crate) struct Tunnels {
    /// One slot per profile, held across `open` so two sessions of that
    /// profile opening at once share one tunnel. Each its own lock: a
    /// profile waiting on a passphrase prompt or a slow SSH host doesn't
    /// hold up another's.
    open: std::sync::Mutex<HashMap<ConnectionId, Slot>>,
}

impl Tunnels {
    /// The profile's tunnel if one is open, else the one `open` makes.
    pub async fn lease(
        &self,
        cfg: &ConnectionConfig,
        open: impl Future<Output = Result<Box<dyn Tunnel>, DbError>>,
    ) -> Result<Arc<dyn Tunnel>, DbError> {
        let slot = {
            let mut slots = self.open.lock().unwrap_or_else(|p| p.into_inner());
            // Profiles with no tunnel open and no one opening one go. A
            // slot another lease holds (maybe not locked yet) stays.
            slots.retain(|_, s| {
                Arc::strong_count(s) > 1
                    || s.try_lock()
                        .is_ok_and(|w| w.as_ref().is_some_and(|w| w.strong_count() > 0))
            });
            slots.entry(cfg.id).or_default().clone()
        };
        let mut held = slot.lock().await;
        // A tunnel whose SSH connection has ended (the Mac slept) isn't
        // lent again: every reconnect through it would fail.
        if let Some(t) = held
            .as_ref()
            .and_then(Weak::upgrade)
            .filter(|t| t.is_alive())
        {
            return Ok(t);
        }
        let t: Arc<dyn Tunnel> = Arc::from(open.await?);
        *held = Some(Arc::downgrade(&t));
        Ok(t)
    }
}
