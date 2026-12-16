//! The IdP metadata held by a node: read once from a file or inline text, or fetched from a URL
//! by a background task every [`REFRESH_SECS`]. The request path only reads what is held.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::time::Duration;

use super::metadata::{Idp, parse};
use crate::security_fetch::Fetch;
use crate::security_jwt::WallClock;

/// Seconds between two fetches of URL metadata.
pub const REFRESH_SECS: u64 = 600;
/// The pause before the next fetch while no metadata is held, seconds.
pub const RETRY_SECS: u64 = 30;
/// Seconds without a good fetch after which the metadata is dropped.
pub const MAX_STALE_SECS: u64 = 24 * 60 * 60;

/// The metadata of one IdP.
pub struct Live {
    url: Option<String>,
    entity_id: String,
    fetch: Fetch,
    now: WallClock,
    idp: RwLock<Option<Arc<Idp>>>,
    last_ok: AtomicU64,
    error: Mutex<Option<String>>,
    stop: Arc<Stop>,
}

/// Set when the metadata is dropped, so its task ends at once rather than at its next wake.
#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    woken: Condvar,
}

impl Stop {
    /// Waits `pause`, or less if stopped; gives whether it was stopped.
    fn wait(&self, pause: Duration) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (stopped, _) = self
            .woken
            .wait_timeout_while(stopped, pause, |s| !*s)
            .unwrap_or_else(PoisonError::into_inner);
        *stopped
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        *self
            .stop
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.stop.woken.notify_all();
    }
}

impl Live {
    /// Metadata read from fixed text, checked now.
    ///
    /// # Errors
    ///
    /// The text does not describe `entity_id` as a usable IdP.
    pub fn fixed(xml: &[u8], entity_id: &str, now: WallClock) -> Result<Arc<Self>, String> {
        let idp = parse(xml, entity_id)?;
        Ok(Arc::new(Self {
            url: None,
            entity_id: entity_id.to_owned(),
            fetch: Arc::new(|_| Err("fixed metadata is not fetched".to_owned())),
            last_ok: AtomicU64::new(now()),
            now,
            idp: RwLock::new(Some(Arc::new(idp))),
            error: Mutex::new(None),
            stop: Arc::default(),
        }))
    }

    /// Metadata fetched from `url`, empty until the first fetch succeeds.
    #[must_use]
    pub fn fetched(url: &str, entity_id: &str, fetch: Fetch, now: WallClock) -> Arc<Self> {
        Arc::new(Self {
            url: Some(url.to_owned()),
            entity_id: entity_id.to_owned(),
            fetch,
            last_ok: AtomicU64::new(now()),
            now,
            idp: RwLock::new(None),
            error: Mutex::new(None),
            stop: Arc::default(),
        })
    }

    /// The metadata held, if any.
    #[must_use]
    pub fn current(&self) -> Option<Arc<Idp>> {
        self.idp
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Why the last fetch failed, if it did.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Fetches and replaces the metadata. A failure keeps the last good copy until it is
    /// [`MAX_STALE_SECS`] old. Fixed metadata does nothing.
    ///
    /// # Errors
    ///
    /// Why the fetch or the parse failed.
    pub fn refresh(&self) -> Result<(), String> {
        let Some(url) = &self.url else {
            return Ok(());
        };
        let now = (self.now)();
        let result = (self.fetch)(url).and_then(|body| parse(&body, &self.entity_id));
        let mut error = self.error.lock().unwrap_or_else(PoisonError::into_inner);
        let mut held = self.idp.write().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(idp) => {
                *held = Some(Arc::new(idp));
                self.last_ok.store(now, Ordering::SeqCst);
                *error = None;
                Ok(())
            }
            Err(e) => {
                if now.saturating_sub(self.last_ok.load(Ordering::SeqCst)) >= MAX_STALE_SECS {
                    *held = None;
                }
                *error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Starts the task that fetches now and then every [`REFRESH_SECS`], or every
    /// [`RETRY_SECS`] while nothing is held; nothing for fixed metadata. It ends when the last
    /// handle is dropped.
    pub fn spawn(self: &Arc<Self>) {
        self.spawn_every(
            Duration::from_secs(REFRESH_SECS),
            Duration::from_secs(RETRY_SECS),
        );
    }

    fn spawn_every(self: &Arc<Self>, every: Duration, retry: Duration) {
        if self.url.is_none() {
            return;
        }
        let weak = Arc::downgrade(self);
        let stop = Arc::clone(&self.stop);
        let started = std::thread::Builder::new()
            .name("oss-saml-metadata".to_owned())
            .spawn(move || {
                while let Some(live) = weak.upgrade() {
                    let _ = live.refresh();
                    let pause = if live.current().is_some() {
                        every
                    } else {
                        retry
                    };
                    drop(live);
                    if stop.wait(pause) {
                        return;
                    }
                }
            });
        // A node that cannot start the task refuses SAML logins, as when the IdP is down.
        if let Err(e) = started {
            *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.to_string());
        }
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
