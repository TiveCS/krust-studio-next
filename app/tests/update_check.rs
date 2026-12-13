mod common;

use std::{cell::Cell, rc::Rc};

use gpui_kit::{AppContext as _, Window, base::test_support::texts, test::TestWindowExt as _};
use krust_core::update::{Release, Version};

const PAGE: &str = "https://github.com/TiveCS/krust-studio-next/releases/tag/v0.99.0";

/// Whether `text` is painted and visible.
fn shows(window: &Window, text: &str) -> bool {
    texts(window)
        .iter()
        .any(|painted| painted.visible() && painted.text().contains(text))
}

#[gpui_kit::test]
fn the_status_bar_offers_a_newer_release_and_opens_its_page(cx: &mut gpui_kit::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("status-update").is_none());
        assert!(!shows(window, "Update available"));
    })
    .unwrap();

    // A newer release must redraw the window by itself, without any input.
    let redraws = Rc::new(Cell::new(0));
    let _redrawn = cx.update(|cx| {
        let redraws = redraws.clone();
        cx.observe(&fixture.shell, move |_, _| redraws.set(redraws.get() + 1))
    });
    cx.update(|cx| {
        fixture.state.update.update(cx, |update, cx| {
            *update = Some(Release {
                version: Version {
                    major: 0,
                    minor: 99,
                    patch: 0,
                },
                page: PAGE.into(),
            });
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(
        redraws.get() > 0,
        "the shell did not redraw for the release"
    );

    assert_eq!(cx.opened_url(), None);
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(shows(window, "Update available: v0.99.0"));
        window.click("status-update", cx);
    })
    .unwrap();
    assert_eq!(cx.opened_url().as_deref(), Some(PAGE));
}
