use std::time::Duration;

use app::settings::REPOSITORY_URL;
use gpui_kit::{
    AppContext as _, ScrollDelta, TestAppContext,
    base::test_support::texts,
    point, px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};

use crate::common::{self, label};

const WAIT: Duration = Duration::from_secs(2);

#[cfg(target_os = "macos")]
const OPEN_SETTINGS_KEY: &str = "cmd-,";
#[cfg(not(target_os = "macos"))]
const OPEN_SETTINGS_KEY: &str = "ctrl-,";

#[cfg(target_os = "macos")]
const PRIMARY: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
const PRIMARY: &str = "Ctrl";

#[gpui_kit::test]
async fn gear_button_and_shortcut_open_settings_and_escape_or_close_closes_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(label(window, "open-settings"), "Settings");
        window.press(OPEN_SETTINGS_KEY, cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-dialog").is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.press(OPEN_SETTINGS_KEY, cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("open-settings", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-dialog").is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("settings-close", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.press(OPEN_SETTINGS_KEY, cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-dialog").is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;
}

#[gpui_kit::test]
async fn settings_shows_general_keyboard_and_about_only(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let expected_dir = dir.path().display().to_string();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("open-settings", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-general").is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(label(window, "settings-section-general"), "General");
        assert_eq!(label(window, "settings-section-keyboard"), "Keyboard");
        assert_eq!(label(window, "settings-section-about"), "About");

        let painted: Vec<String> = texts(window)
            .into_iter()
            .filter(|t| t.visible())
            .map(|t| t.text().to_owned())
            .collect();
        for omitted in ["Appearance", "Connections", "Tools", "Activity"] {
            assert!(
                !painted.iter().any(|text| text == omitted),
                "deferred section {omitted} should not appear yet: {painted:?}"
            );
        }

        let mut dialog = window.within("dialog");
        assert_eq!(
            dialog.find("settings-config-dir").value(),
            Some(expected_dir.as_str())
        );
        dialog.click("settings-config-dir", cx);
        dialog.input("mutated", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("settings-config-dir").value(),
            Some(expected_dir.as_str()),
            "config folder input must stay read-only"
        );
        window
            .within("dialog")
            .click("settings-section-keyboard", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-keyboard").is_some()
    })
    .await;

    let quick_open_p = format!("{PRIMARY} P");
    let quick_open_k = format!("{PRIMARY} K");
    let new_query_keys = format!("{PRIMARY} N");
    let refresh_tab_keys = format!("{PRIMARY} R");
    let run_query_keys = format!("{PRIMARY} Enter");
    let run_script_keys = format!("{PRIMARY} Shift Enter");
    let open_settings_keys = format!("{PRIMARY} ,");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let painted: Vec<String> = texts(window)
            .into_iter()
            .filter(|t| t.visible())
            .map(|t| t.text().to_owned())
            .collect();
        for expected in [
            "Quick open",
            quick_open_p.as_str(),
            quick_open_k.as_str(),
            "New query",
            new_query_keys.as_str(),
            "Refresh tab",
            refresh_tab_keys.as_str(),
            "Run query",
            run_query_keys.as_str(),
            "Run script",
            run_script_keys.as_str(),
            "Open settings",
            open_settings_keys.as_str(),
            "Split right",
        ] {
            assert!(
                painted.iter().any(|text| text == expected),
                "Keyboard section did not paint {expected:?}: {painted:?}"
            );
        }
        assert_eq!(
            label(window, "shortcut-quick-open"),
            format!("Quick open: {quick_open_p} / {quick_open_k}")
        );
        assert_eq!(
            label(window, "shortcut-new-query"),
            format!("New query: {new_query_keys}")
        );
        assert_eq!(
            label(window, "shortcut-refresh-tab"),
            format!("Refresh tab: {refresh_tab_keys}")
        );
        assert_eq!(
            label(window, "shortcut-run-query"),
            format!("Run query: {run_query_keys}")
        );
        assert_eq!(
            label(window, "shortcut-accept-completion"),
            "Accept completion: Tab / Enter"
        );
        assert_eq!(
            label(window, "shortcut-toggle-line-comment"),
            format!("Toggle line comment: {PRIMARY} /")
        );
        assert_eq!(
            label(window, "shortcut-close-tab"),
            format!("Close tab: {PRIMARY} W")
        );
        // Commands with no keys run from the palette only.
        assert!(window.try_find("shortcut-new-connection").is_none());

        // The list is longer than the dialog.
        window.scroll(
            "shortcut-run-query",
            ScrollDelta::Pixels(point(px(0.), px(-200.))),
            cx,
        );
        let painted: Vec<String> = texts(window)
            .into_iter()
            .filter(|t| t.visible())
            .map(|t| t.text().to_owned())
            .collect();
        for expected in ["Show completions", "Ctrl Space"] {
            assert!(
                painted.iter().any(|text| text == expected),
                "Keyboard section did not paint {expected:?}: {painted:?}"
            );
        }
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("settings-section-about", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("settings-about").is_some()
    })
    .await;

    let expected_version = format!("krust v{}", krust_core::VERSION);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let painted: Vec<String> = texts(window)
            .into_iter()
            .filter(|t| t.visible())
            .map(|t| t.text().to_owned())
            .collect();
        for expected in ["krust", expected_version.as_str(), REPOSITORY_URL, "MIT"] {
            assert!(
                painted.iter().any(|text| text == expected),
                "About section did not paint {expected:?}: {painted:?}"
            );
        }
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;
}
