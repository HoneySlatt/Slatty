//! Helpers shared by the background work of the interface.

use std::time::{Duration, Instant};

use futures::{SinkExt, Stream};
use slatty_core::account::Account;
use slatty_core::installer::{Copies, Progress};

use crate::{Core, Message, err};

/// Passes progress from the core to the interface at most four times a second.
pub struct Throttle<P = Progress> {
    tx: tokio::sync::mpsc::UnboundedSender<P>,
    last: std::sync::Mutex<Option<Instant>>,
}

impl<P> Throttle<P> {
    pub fn report(&self, p: P) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
            *last = Some(Instant::now());
            let _ = self.tx.send(p);
        }
    }

    /// Passes a change of step at once, whenever the last report was.
    pub fn report_now(&self, p: P) {
        let _ = self.tx.send(p);
    }
}

/// Runs `work` and streams its progress, then the message it ends with.
pub fn progress_stream<P, F, Fut>(
    work: F,
    on_progress: impl Fn(P) -> Message + Send + 'static,
) -> impl Stream<Item = Message>
where
    P: Send + 'static,
    F: FnOnce(Throttle<P>) -> Fut + Send + 'static,
    Fut: Future<Output = Message> + Send,
{
    crate::task::channel(64, async move |mut output| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let run = work(Throttle {
            tx,
            last: std::sync::Mutex::new(None),
        });
        let mut forward_out = output.clone();
        let forward = async move {
            while let Some(p) = rx.recv().await {
                let _ = forward_out.send(on_progress(p)).await;
            }
        };
        let (done, ()) = tokio::join!(run, forward);
        let _ = output.send(done).await;
    })
}

/// Valid GOG tokens of the signed-in account.
pub async fn tokens(core: &Core) -> Result<slatty_core::auth::Tokens, String> {
    let mut account = Account::load(&core.db, &core.dirs).await.map_err(err)?;
    account.tokens(&core.http).await.map_err(err).cloned()
}

/// Refuses queued account work if sign-in changed before the task loaded its credentials.
pub async fn tokens_for(core: &Core, user_id: &str) -> Result<slatty_core::auth::Tokens, String> {
    let mut account = Account::load_for(&core.db, &core.dirs, user_id)
        .await
        .map_err(err)?;
    account.tokens(&core.http).await.map_err(err).cloned()
}

/// What an operation that changes a game's files tells before it ends.
pub enum Told {
    Progress(Progress),
    /// Copies made of files the person may have changed or added, by an operation that then
    /// stopped, or by an install; a repair or an update that ends tells them in its result.
    Copied(Copies),
}

/// `None` when the user paused the work, else the error to show.
pub fn paused_or(e: slatty_core::Error) -> Option<String> {
    match e.cause() {
        slatty_core::Error::Cancelled => None,
        _ => Some(e.to_string()),
    }
}

/// `paused_or`, telling first of the copies made before it stopped.
pub fn stopped(throttle: &Throttle<Told>, e: slatty_core::Error) -> Option<String> {
    if let Some(copies) = e.copies() {
        throttle.report_now(Told::Copied(copies.clone()));
    }
    paused_or(e)
}
