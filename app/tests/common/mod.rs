//! Opens the real main window over a connection store in a temporary folder,
//! with passwords in memory.
#![allow(dead_code)]

use std::{
    future::Future as _,
    path::Path,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, Task, TestAppContext, Window};
use krust_core::connections::{ConnectionStore, MemorySecrets};

pub struct Fixture {
    pub window: AnyWindowHandle,
    pub shell: Entity<app::shell::Shell>,
    pub state: app::AppState,
    pub secrets: Arc<MemorySecrets>,
}

/// Opens the main window on the store in `dir`.
pub fn open(cx: &mut TestAppContext, dir: &Path) -> Fixture {
    // Driver calls run on the core tokio runtime and wake GPUI tasks from its
    // threads; without this the test scheduler reports them as nondeterminism.
    cx.executor().allow_parking();
    cx.update(|cx| {
        app::init(cx);
        cx.set_reduce_motion(true);
    });
    let secrets = Arc::new(MemorySecrets::default());
    let store = ConnectionStore::open(dir, secrets.clone());
    let state = cx.update(|cx| app::AppState::new(store, cx));
    let opening = cx.update({
        let state = state.clone();
        |cx| app::open_main_window(state, cx)
    });
    cx.run_until_parked();
    let (window, shell) = finished(opening).expect("the main window opens");
    Fixture {
        window,
        shell,
        state,
        secrets,
    }
}

/// The output of a task that `run_until_parked` has already driven to the end.
pub fn finished<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

/// Runs the app until `ready` holds, waiting in real time: driver calls run
/// on the core tokio runtime, outside the test executor's clock.
pub fn settle(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    timeout: Duration,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let started = Instant::now();
    loop {
        cx.run_until_parked();
        let done = cx
            .update_window(window, |_, window, cx| {
                gpui_kit::test::TestWindowExt::render_frame(window, cx);
                ready(window, cx)
            })
            .expect("the window is open");
        if done {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "the condition did not hold within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn live() -> bool {
    let live = std::env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("live part skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}
