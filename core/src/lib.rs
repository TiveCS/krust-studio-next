//! Drivers and domain logic for krust. No UI types live here, so this crate
//! builds and tests without a window.

use std::{future::Future, sync::LazyLock};

use tokio::{runtime::Runtime, task::JoinHandle};

mod atomic_write;
pub mod connections;
pub mod history;
pub mod json;
pub mod layout;
pub mod model;
pub mod preferences;
pub mod redis;
pub mod s3;
pub mod sql;
pub mod ssh;
pub mod update;
pub mod workspace;

/// The krust version that the app shows.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("krust-core")
        .enable_all()
        .build()
        .expect("start the core tokio runtime")
});

/// Runs `future` on the core tokio runtime.
///
/// GPUI runs its own executor, so a view awaits the returned handle inside a
/// GPUI task and the I/O itself stays on tokio.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    RUNTIME.spawn(future)
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::Arc,
        task::{Context, Poll, Wake},
        thread::{self, Thread},
    };

    use super::*;

    /// Polls `future` on the calling thread, outside any tokio runtime, the way
    /// a GPUI task awaits a core handle.
    fn block_on<F: Future>(future: F) -> F::Output {
        struct Unpark(Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Arc::new(Unpark(thread::current())).into();
        let mut cx = Context::from_waker(&waker);
        let mut future = pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(output) => return output,
                Poll::Pending => thread::park(),
            }
        }
    }

    #[test]
    fn spawned_work_runs_on_tokio_and_returns_to_a_foreign_executor() {
        let in_tokio = spawn(async {
            tokio::task::yield_now().await;
            tokio::runtime::Handle::try_current().is_ok()
        });
        assert!(block_on(in_tokio).unwrap());
    }
}
