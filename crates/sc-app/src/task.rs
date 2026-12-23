//! Background work started by a view and collected in a later frame.

use tokio::sync::oneshot;

/// A running background task with a result.
///
/// Dropping it discards the result, the work itself runs on.
#[derive(Debug)]
pub struct Task<T>(oneshot::Receiver<T>);

impl<T: Send + 'static> Task<T> {
    /// Runs `future` on the runtime and repaints the GUI when it is done.
    pub fn spawn(
        runtime: &tokio::runtime::Handle,
        ctx: &egui::Context,
        future: impl Future<Output = T> + Send + 'static,
    ) -> Self {
        let (tx, rx) = oneshot::channel();
        let ctx = ctx.clone();
        runtime.spawn(async move {
            let _ = tx.send(future.await);
            ctx.request_repaint();
        });
        Self(rx)
    }

    /// The result once it is there, `Err(TaskLost)` if the task panicked.
    pub fn poll(&mut self) -> Option<Result<T, TaskLost>> {
        match self.0.try_recv() {
            Ok(value) => Some(Ok(value)),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(Err(TaskLost)),
        }
    }
}

/// Takes the result out of an optional task and clears it when finished.
pub fn take<T: Send + 'static>(slot: &mut Option<Task<T>>) -> Option<Result<T, TaskLost>> {
    let result = slot.as_mut()?.poll()?;
    *slot = None;
    Some(result)
}

/// The task ended without a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Die Hintergrundaufgabe wurde unerwartet beendet")]
pub struct TaskLost;
