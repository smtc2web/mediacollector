//! Private platform backends.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
use crate::error::Error;
use crate::error::Result;
use crate::manager::ManagerOptions;
use crate::types::{SessionId, SessionInfo};

pub(crate) type Wake = ();

pub(crate) struct PollOutcome {
    pub(crate) sessions: Vec<SessionInfo>,
    pub(crate) os_current: Option<SessionId>,
}

pub(crate) trait Backend {
    fn poll(&mut self) -> Result<PollOutcome>;
    fn wait(&mut self, timeout: Duration);
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub(crate) fn create(
    options: ManagerOptions,
    wake_rx: Receiver<Wake>,
    wake_tx: Sender<Wake>,
) -> Result<Box<dyn Backend>> {
    #[cfg(target_os = "linux")]
    {
        linux::create(options, wake_rx, wake_tx)
    }

    #[cfg(target_os = "windows")]
    {
        windows::create(options, wake_rx, wake_tx)
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (options, wake_rx, wake_tx);
        Err(Error::UnsupportedPlatform)
    }
}
