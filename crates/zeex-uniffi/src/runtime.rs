use std::sync::{Arc, Mutex};

use zeex_core::{CoreCommand, CoreEvent, CoreRuntime, ZeexError};

#[derive(Debug, uniffi::Object)]
pub struct ZeexCoreRuntime {
    inner: Mutex<CoreRuntime>,
}

#[uniffi::export]
impl ZeexCoreRuntime {
    #[uniffi::constructor]
    pub fn open(storage_root: String) -> Result<Arc<Self>, ZeexError> {
        let runtime = CoreRuntime::open(storage_root)?;
        Ok(Arc::new(Self {
            inner: Mutex::new(runtime),
        }))
    }

    pub fn execute(&self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        let mut runtime = self.inner.lock().map_err(|_| ZeexError::Internal {
            detail: String::from("core runtime lock poisoned"),
        })?;
        runtime.execute(command)
    }
}
