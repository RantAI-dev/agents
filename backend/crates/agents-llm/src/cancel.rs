//! Cooperative cancellation for streaming calls.
//!
//! A `watch` channel is the cheapest way to let one owner (the answer guard, a dropped client)
//! signal every reader of a stream without an allocation per poll. The sender is kept alive by the
//! receiver so `cancelled()` cannot resolve just because the handle was dropped.

use tokio::sync::watch;

#[derive(Debug, Clone)]
pub struct Cancel {
    rx: watch::Receiver<bool>,
    _keepalive: watch::Sender<bool>,
}

#[derive(Debug, Clone)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
}

impl CancelHandle {
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }
}

impl Cancel {
    #[must_use]
    pub fn never() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { rx, _keepalive: tx }
    }

    #[must_use]
    pub fn channel() -> (CancelHandle, Self) {
        let (tx, rx) = watch::channel(false);
        (CancelHandle { tx: tx.clone() }, Self { rx, _keepalive: tx })
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow_and_update() {
                return;
            }
        }
    }
}
