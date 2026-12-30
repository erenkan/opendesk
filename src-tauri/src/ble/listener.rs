//! Owns the background task that forwards BLE notifications to the UI.

use std::future::Future;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// At most one forwarding task runs at a time. A second one would deliver
/// every height update twice.
#[derive(Default)]
pub struct Listener {
    task: Option<(JoinHandle<()>, CancellationToken)>,
}

impl Listener {
    pub fn is_running(&self) -> bool {
        self.task.as_ref().is_some_and(|(h, _)| !h.is_finished())
    }

    pub async fn stop(&mut self) {
        if let Some((handle, cancel)) = self.task.take() {
            cancel.cancel();
            let _ = handle.await;
        }
    }

    /// Start `run`, replacing the current task.
    pub async fn start<F>(&mut self, run: impl FnOnce(CancellationToken) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.stop().await;
        let cancel = CancellationToken::new();
        self.task = Some((tokio::spawn(run(cancel.clone())), cancel));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use super::Listener;

    #[tokio::test]
    async fn starting_again_stops_the_previous_task() {
        let running = Arc::new(AtomicU32::new(0));
        let mut listener = Listener::default();

        for _ in 0..3 {
            let running = running.clone();
            listener
                .start(|cancel| async move {
                    running.fetch_add(1, Ordering::SeqCst);
                    cancel.cancelled().await;
                    running.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            tokio::task::yield_now().await;
        }

        assert_eq!(running.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn is_not_running_after_stop() {
        let mut listener = Listener::default();
        listener
            .start(|cancel| async move { cancel.cancelled().await })
            .await;
        assert!(listener.is_running());

        listener.stop().await;
        assert!(!listener.is_running());
    }
}
