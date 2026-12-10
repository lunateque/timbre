//! Per-`(user, provider)` concurrent stream read permits.
//!
//! Permits are held by the active [`Chunks`] body returned to HTTP streaming
//! and released deterministically on `Drop` (EOF, error, or client disconnect).

use crate::failures::ProvidersFailure;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use timbre_kernel::Fallible;
use timbre_kernel::entity::ProviderId;
use timbre_kernel::http::Chunks;
use timbre_kernel::identity::UserName;

/// Bounded per-`(user, provider)` stream concurrency tracker.
pub(crate) struct StreamPermits {
    max_per_user: usize,
    counts: Arc<Mutex<HashMap<(UserName, ProviderId), usize>>>,
}

impl StreamPermits {
    /// Construct a permit pool allowing at most `max_per_user` concurrent read
    /// streams per `(user, provider)`.
    pub(crate) fn new(max_per_user: usize) -> Self {
        Self {
            max_per_user: max_per_user.max(1),
            counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Try to acquire one active stream permit for `(user, provider)`.
    ///
    /// # Errors
    /// Returns `providers.busy` (`503`) if the user already holds the maximum
    /// number of open streams on `provider`.
    pub(crate) fn try_acquire(
        &self,
        user: &UserName,
        provider: &ProviderId,
    ) -> Fallible<StreamPermit> {
        let key = (user.clone(), provider.clone());
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let current = counts.get(&key).copied().unwrap_or(0);
        if current >= self.max_per_user {
            return Err(ProvidersFailure::Busy.boxed());
        }
        counts.insert(key.clone(), current + 1);
        Ok(StreamPermit {
            key,
            counts: Arc::clone(&self.counts),
        })
    }
}

/// RAII stream permit released on drop.
pub(crate) struct StreamPermit {
    key: (UserName, ProviderId),
    counts: Arc<Mutex<HashMap<(UserName, ProviderId), usize>>>,
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

/// Wraps a streaming [`Chunks`] body together with its [`StreamPermit`] so the
/// permit lives for the exact lifetime of the active read.
pub(crate) struct PermitChunks<C> {
    inner: C,
    _permit: StreamPermit,
}

impl<C> PermitChunks<C> {
    pub(crate) const fn new(inner: C, permit: StreamPermit) -> Self {
        Self {
            inner,
            _permit: permit,
        }
    }
}

impl<C: Chunks + Unpin> Chunks for PermitChunks<C> {
    fn poll_chunk(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Fallible<Vec<u8>>>> {
        Pin::new(&mut self.inner).poll_chunk(cx)
    }
}

/// Wraps a pinned boxed [`Chunks`] trait object together with its [`StreamPermit`].
pub(crate) struct PermitBoxChunks {
    inner: Pin<Box<dyn Chunks + Send + Sync>>,
    _permit: StreamPermit,
}

impl PermitBoxChunks {
    pub(crate) fn new(inner: Pin<Box<dyn Chunks + Send + Sync>>, permit: StreamPermit) -> Self {
        Self {
            inner,
            _permit: permit,
        }
    }
}

impl Chunks for PermitBoxChunks {
    fn poll_chunk(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Fallible<Vec<u8>>>> {
        self.inner.as_mut().poll_chunk(cx)
    }
}
