//! The tokio runtime that owns all network I/O.
//!
//! gpui has its own executors; we keep tokio separate and await its
//! `JoinHandle`s from gpui tasks (they are executor-agnostic futures).

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn init() {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("moonlight-io")
            .enable_all()
            .build()
            .expect("failed to start tokio runtime")
    });
}

fn runtime() -> &'static Runtime {
    RUNTIME.get().expect("rt::init not called")
}

/// Run `fut` on the I/O runtime; await the result from any executor.
pub async fn io<T: Send + 'static>(fut: impl Future<Output = T> + Send + 'static) -> T {
    match runtime().spawn(fut).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// Run CPU-heavy blocking work (e.g. RSA keygen) off the UI thread.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match runtime().spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// Spawn a long-lived task on the I/O runtime.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(fut)
}
