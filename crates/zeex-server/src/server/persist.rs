use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::RwLock;
use tokio::task::AbortHandle;
use zeex_core::{CoreRuntime, ZeexError};

const DEFERRED_PERSIST_DEBOUNCE: Duration = Duration::from_millis(150);

pub(crate) struct DeferredPersist {
    runtime: Arc<RwLock<CoreRuntime>>,
    dirty: AtomicBool,
    pending: Mutex<Option<AbortHandle>>,
}

impl DeferredPersist {
    pub(crate) fn new(runtime: Arc<RwLock<CoreRuntime>>) -> Self {
        Self {
            runtime,
            dirty: AtomicBool::new(false),
            pending: Mutex::new(None),
        }
    }

    pub(crate) fn schedule(self: &Arc<Self>) {
        self.dirty.store(true, Ordering::Release);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Ok(mut slot) = self.pending.lock() else {
            return;
        };
        if let Some(previous) = slot.take() {
            previous.abort();
        }
        let this = Arc::clone(self);
        let task = handle.spawn(async move {
            tokio::time::sleep(DEFERRED_PERSIST_DEBOUNCE).await;
            if this.dirty.swap(false, Ordering::AcqRel) {
                let _ = this.commit_once().await;
            }
        });
        *slot = Some(task.abort_handle());
    }

    pub(crate) async fn flush_now(&self) -> Result<(), ZeexError> {
        self.cancel();
        self.dirty.store(false, Ordering::Release);
        self.commit_once().await
    }

    pub(crate) fn cancel(&self) {
        if let Ok(mut slot) = self.pending.lock()
            && let Some(handle) = slot.take()
        {
            handle.abort();
        }
    }

    async fn commit_once(&self) -> Result<(), ZeexError> {
        let prepared = {
            let runtime = self.runtime.read().await;
            runtime.prepare_persisted_state_write()?
        };
        let Some(write) = prepared else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || write.commit())
            .await
            .map_err(|_| ZeexError::Internal {
                detail: String::from("persisted runtime state worker stopped"),
            })?
    }
}
