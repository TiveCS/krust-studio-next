use std::{
    future::Future as _,
    pin::pin,
    task::{Context, Poll, Waker},
};

use gpui_kit::{
    AppContext as _, Task, TestAppContext, base::test_support::texts, component::ActiveTheme as _,
};

/// The output of a task that `run_until_parked` has already driven to the end.
fn finished<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

#[gpui_kit::test]
fn main_window_paints_the_core_version_in_the_dark_theme(cx: &mut TestAppContext) {
    cx.update(app::init);
    let opening = cx.update(app::open_main_window);
    cx.run_until_parked();
    let (window, _) = finished(opening).expect("the main window opens");

    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        let painted = texts(window);
        assert!(
            painted
                .iter()
                .any(|text| text.visible() && text.text().contains(krust_core::VERSION)),
            "version {} was not painted: {painted:?}",
            krust_core::VERSION,
        );
    })
    .unwrap();
    cx.update(|cx| assert!(cx.theme().is_dark()));
}
