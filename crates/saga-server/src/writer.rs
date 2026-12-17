//! Background writes to `state.sqlite`, applied one at a time in the order
//! they were queued. Separate blocking tasks could land out of order: a
//! cooldown written after the clear that followed it would rest a healthy
//! account again after a restart.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use saga_store::Store;

type Job = Box<dyn FnOnce(&Store) + Send>;

pub struct Writer {
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Writer {
    pub fn new(store: Arc<Store>) -> Writer {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("saga-store-writer".into())
            .spawn(move || {
                for job in rx {
                    job(&store);
                }
            })
            .expect("spawn store writer thread");
        Writer { tx: Mutex::new(Some(tx)), thread: Mutex::new(Some(thread)) }
    }

    /// Queue a write; failures are only logged.
    pub fn submit(&self, what: &'static str, f: impl FnOnce(&Store) -> saga_store::Result<()> + Send + 'static) {
        let job: Job = Box::new(move |s| {
            if let Err(e) = f(s) {
                tracing::warn!(error = %e, "failed to save {what}");
            }
        });
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send(job);
        }
    }

    /// Wait until everything queued so far has been written.
    pub async fn flush(&self) {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        {
            let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(tx) = tx.as_ref() else { return };
            if tx.send(Box::new(move |_| {
                let _ = done_tx.send(());
            }))
            .is_err()
            {
                return;
            }
        }
        let _ = done_rx.await;
    }
}

impl Drop for Writer {
    /// Finish pending writes before the process exits.
    fn drop(&mut self) {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saga_store::Cooldown;

    #[tokio::test]
    async fn writes_land_in_queue_order() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let w = Writer::new(store.clone());
        for i in 0..200 {
            let c = Cooldown {
                provider: "p".into(),
                account: "a".into(),
                model: "*".into(),
                until_ms: i64::MAX / 2,
                backoff_level: 0,
                last_error: None,
            };
            w.submit("cooldown", move |s| s.put_cooldown(&c));
            if i % 2 == 1 {
                w.submit("cooldown", |s| s.clear_cooldown("p", "a", "*"));
            }
        }
        w.flush().await;
        assert!(store.load_cooldowns(0).unwrap().is_empty(), "the last write (a clear) wins");
    }
}
