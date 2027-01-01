//! The S3 browser and the activity tray against MinIO in
//! `dev/compose.yaml`, driven through the real window. Runs when
//! `KRUST_LIVE=1`. Each test makes a bucket of its own and removes it.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, ExternalPaths, FileDropEvent, PlatformInput,
    SharedString, TestAppContext, Window, test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, S3Config, Secret},
    s3::{S3Client, Transfer},
};

use crate::{
    common::{self, Fixture, LIVE_WAIT, block, label},
    panes::menu,
    together::leave_before_the_answer,
    windows::popped_one,
};

fn minio() -> S3Config {
    S3Config {
        endpoint: "http://127.0.0.1:19000".into(),
        region: "us-east-1".into(),
        access_key_id: "krust".into(),
        bucket: None,
        path_style: true,
        ssh: None,
    }
}

/// A bucket that goes, with what is in it, when the test ends.
struct Bucket {
    name: String,
    client: Arc<S3Client>,
}

impl Bucket {
    fn create(prefix: &str, objects: &[(&str, &[u8])]) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("{prefix}-{unique}");
        let client = block(async {
            S3Client::connect(&minio(), Some(&Secret::new("krust-dev")), None).await
        })
        .unwrap();
        let bucket = Self {
            name: name.clone(),
            client: Arc::new(client),
        };
        let made = bucket.client.clone();
        block(async move { made.create_bucket(&name).await }).unwrap();
        for (key, bytes) in objects {
            bucket.put(key, bytes);
        }
        bucket
    }

    fn put(&self, key: &str, bytes: &[u8]) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, bytes).unwrap();
        let (client, bucket, key) = (self.client.clone(), self.name.clone(), key.to_owned());
        block(async move {
            client
                .upload(&bucket, &key, &path, &Transfer::default())
                .await
        })
        .unwrap();
    }

    fn keys(&self) -> Vec<String> {
        let (client, bucket) = (self.client.clone(), self.name.clone());
        block(async move { client.list_all(&bucket, "").await })
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect()
    }

    fn read(&self, key: &str) -> Vec<u8> {
        let (client, bucket, key) = (self.client.clone(), self.name.clone(), key.to_owned());
        block(async move { client.read_start(&bucket, &key, 1 << 20).await }).unwrap()
    }
}

impl Drop for Bucket {
    fn drop(&mut self) {
        let (client, bucket) = (self.client.clone(), self.name.clone());
        let removed = block(async move {
            let keys: Vec<String> = client
                .list_all(&bucket, "")
                .await?
                .into_iter()
                .map(|object| object.key)
                .collect();
            client.delete(&bucket, &keys).await?;
            client.delete_bucket(&bucket).await
        });
        if let Err(error) = removed {
            eprintln!("could not remove {}: {error}", self.name);
        }
    }
}

/// Opens the window, connects to MinIO, and opens `bucket` from the tree.
fn open(cx: &mut TestAppContext, dir: &Path, bucket: &Bucket, production: bool) -> Fixture {
    let fixture = common::open(cx, dir);
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-s3"),
                    name: "assets".into(),
                    color: ColorPreset::Amber,
                    icon: "cloud".into(),
                    production,
                    // Limited to the test's bucket, so other tests' buckets
                    // do not push it out of the tree.
                    config: ConnectionConfig::S3(S3Config {
                        bucket: Some(bucket.name.clone()),
                        ..minio()
                    }),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    step(cx, fixture.window, |window, cx| {
        window.click("rail:c-s3", cx)
    });
    let row = place(bucket, "");
    common::settle(cx, fixture.window, LIVE_WAIT, |window, _| {
        window.try_find(row.clone()).is_some()
    });
    step(cx, fixture.window, |window, cx| window.click(row, cx));
    common::settle(cx, fixture.window, LIVE_WAIT, |window, _| {
        window.try_find("s3-counts").is_some()
    });
    fixture
}

fn place(bucket: &Bucket, prefix: &str) -> ElementId {
    SharedString::from(format!("s3-place:{}/{prefix}", bucket.name)).into()
}

fn step(cx: &mut TestAppContext, window: AnyWindowHandle, act: impl FnOnce(&mut Window, &mut App)) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// The names on screen, in order.
fn rows(window: &Window) -> Vec<String> {
    (0..50usize)
        .map_while(|index| window.try_find(("s3-row", index)))
        .filter_map(|row| row.label().map(str::to_owned))
        .collect()
}

#[track_caller]
fn wait_rows(cx: &mut TestAppContext, window: AnyWindowHandle, expected: &[&str]) {
    let started = std::time::Instant::now();
    let mut shown = Vec::new();
    common::settle(cx, window, 2 * LIVE_WAIT, |window, _| {
        shown = rows(window);
        assert!(
            shown == expected || started.elapsed() < LIVE_WAIT,
            "the rows are {shown:?}, not {expected:?}"
        );
        shown == expected
    });
}

fn row(index: usize) -> ElementId {
    ("s3-row", index).into()
}

fn primary(key: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}-{key}")
}

fn clipboard(cx: &mut TestAppContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

#[gpui_kit::test]
fn folders_open_filter_sort_and_show_details(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let bucket = Bucket::create(
        "krust-browse",
        &[
            ("docs/2026/plan.md", b"# Plan"),
            ("docs/notes.txt", b"hello preview"),
            ("docs/raw.bin", &[0, 159, 146, 150]),
            ("docs/z-big.csv", &[b'x'; 3000]),
            ("top.txt", b"top"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &bucket, false);
    let window = fixture.window;
    wait_rows(cx, window, &["docs/", "top.txt"]);

    // Into a folder and back with the keyboard: the way up lands on the
    // folder it came from.
    step(cx, window, |window, cx| window.click(row(0), cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    let docs = ["2026/", "notes.txt", "raw.bin", "z-big.csv"];
    wait_rows(cx, window, &docs);
    step(cx, window, |window, cx| window.press("backspace", cx));
    wait_rows(cx, window, &["docs/", "top.txt"]);
    step(cx, window, |window, cx| window.press("enter", cx));
    wait_rows(cx, window, &docs);
    // The same tab all along, and the tree follows it.
    let targets = cx.update(|cx| fixture.shell.read(cx).tab_targets());
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].title().as_ref(), "docs/");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(place(&bucket, "docs/")).is_some()
    });

    // One picked object shows its details and the start of its text.
    step(cx, window, |window, cx| window.click(row(1), cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("s3-preview-text").is_some() && window.try_find("s3-key").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "s3-key"), "docs/notes.txt");
        assert_eq!(label(window, "s3-size"), "13 B (13 bytes)");
        assert_eq!(label(window, "s3-content-type"), "text/plain");
        assert_eq!(label(window, "s3-storage-class"), "STANDARD");
    })
    .unwrap();
    step(cx, window, |window, cx| window.press(&primary("c"), cx));
    assert_eq!(
        clipboard(cx),
        format!("s3://{}/docs/notes.txt", bucket.name)
    );
    step(cx, window, |window, cx| window.click("s3-copy-link", cx));
    let link = format!("http://127.0.0.1:19000/{}/docs/notes.txt?", bucket.name);
    common::settle(cx, window, LIVE_WAIT, |_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|text| text.starts_with(&link) && text.contains("X-Amz-Expires=3600"))
    });
    step(cx, window, |window, cx| window.press("down", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "s3-preview-note") == "No preview for this type"
    });

    // Shift stretches the pick; two picks have no details.
    step(cx, window, |window, cx| window.press("shift-up", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("s3-details").is_none());
        assert!(label(window, "s3-status").contains("2 selected"));
    })
    .unwrap();

    // The largest first; folders stay on top.
    step(cx, window, |window, cx| window.click("s3-by-size", cx));
    wait_rows(cx, window, &["2026/", "z-big.csv", "notes.txt", "raw.bin"]);
    step(cx, window, |window, cx| window.click("s3-by-size", cx));
    wait_rows(cx, window, &["2026/", "raw.bin", "notes.txt", "z-big.csv"]);

    step(cx, window, |window, cx| {
        window.click("s3-filter", cx);
        window.input("OTES", cx);
        window.press("enter", cx);
    });
    wait_rows(cx, window, &["notes.txt"]);

    // The path goes back up, and drops the filter.
    step(cx, window, |window, cx| {
        window.click(("s3-crumb", 0usize), cx)
    });
    wait_rows(cx, window, &["docs/", "top.txt"]);

    // The order stays from folder to folder.
    step(cx, window, |window, cx| window.click("s3-by-name", cx));

    // Quick open finds the folder by its path.
    step(cx, window, |window, cx| window.press(&primary("p"), cx));
    let found = ElementId::from(SharedString::from(format!(
        "quick-open-row:s3:c-s3:{}/docs/",
        bucket.name
    )));
    step(cx, window, |window, cx| window.input("docs/", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find(found).is_some());
    });
    step(cx, window, |window, cx| window.press("escape", cx));

    // The folder tab comes back after a reconnect.
    step(cx, window, |window, cx| {
        window.click(place(&bucket, "docs/"), cx)
    });
    wait_rows(cx, window, &docs);
    step(cx, window, |window, cx| window.click("disconnect", cx));
    step(cx, window, |window, cx| window.click("connect", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| rows(window) == docs);
}

/// Answers the open file picker.
fn answer_picker(cx: &mut TestAppContext, paths: Vec<PathBuf>) {
    assert!(cx.did_prompt_for_paths(), "a file picker is open");
    cx.simulate_path_prompt_response(|_| Some(paths));
}

fn menu_click(cx: &mut TestAppContext, window: AnyWindowHandle, item: &str) {
    step(cx, window, |window, cx| {
        let item = window.within("popup-menu").find_by_label(item);
        let id = item.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

/// Definition of done, step 7, through the window.
#[gpui_kit::test]
fn files_upload_download_and_delete(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let bucket = Bucket::create(
        "krust-files",
        &[("in/a.txt", b"old a"), ("in/b.txt", b"old b")],
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &bucket, true);
    let window = fixture.window;
    step(cx, window, |window, cx| window.double_click(row(0), cx));
    wait_rows(cx, window, &["a.txt", "b.txt"]);

    let local = tempfile::tempdir().unwrap();
    let big: Vec<u8> = (0..20_000_000u32).map(|n| ((n * 31) >> 3) as u8).collect();
    for (name, bytes) in [
        ("a.txt", &b"new a"[..]),
        ("b.txt", b"new b"),
        ("big.bin", &big),
    ] {
        std::fs::write(local.path().join(name), bytes).unwrap();
    }
    step(cx, window, |window, cx| window.click("s3-upload", cx));
    menu_click(cx, window, "Files…");
    answer_picker(
        cx,
        ["a.txt", "b.txt", "big.bin"]
            .map(|name| local.path().join(name))
            .to_vec(),
    );

    // Two names are taken: keep both of the first, replace the second.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "s3-taken-dialog") == "a.txt already exists"
    });
    step(cx, window, |window, cx| window.click("s3-taken-keep", cx));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "s3-taken-dialog"), "b.txt already exists");
        window.click("s3-taken-replace", cx);
    });
    wait_rows(cx, window, &["a (1).txt", "a.txt", "b.txt", "big.bin"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "activity").starts_with("3 of 3 files")
    });
    assert_eq!(bucket.read("in/a.txt"), b"old a");
    assert_eq!(bucket.read("in/a (1).txt"), b"new a");
    assert_eq!(bucket.read("in/b.txt"), b"new b");

    // One object downloads to the path the user names, byte for byte.
    step(cx, window, |window, cx| window.click(row(3), cx));
    step(cx, window, |window, cx| window.click("s3-download", cx));
    let to = local.path().join("back.bin");
    let chosen = to.clone();
    cx.simulate_new_path_selection(|_| Some(chosen));
    common::settle(cx, window, LIVE_WAIT, |_, _| to.exists());
    assert!(std::fs::read(&to).unwrap() == big, "the bytes differ");

    // On a Production connection Delete waits for the tick.
    step(cx, window, |window, cx| window.click(row(0), cx));
    step(cx, window, |window, cx| window.press("shift-down", cx));
    step(cx, window, |window, cx| window.press("delete", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "s3-delete-dialog") == "Delete 2 objects?"
    });
    step(cx, window, |window, cx| {
        assert_eq!(window.find("s3-delete-confirm").disabled(), Some(true));
        window.click("s3-delete-tick", cx);
    });
    step(cx, window, |window, cx| {
        window.click("s3-delete-confirm", cx)
    });
    wait_rows(cx, window, &["b.txt", "big.bin"]);
    assert_eq!(bucket.keys(), ["in/b.txt", "in/big.bin"]);

    // A new folder shows here and in the tree, and a folder deletes whole.
    step(cx, window, |window, cx| window.click("s3-new-folder", cx));
    // Enter without a name says so, and the dialog stays.
    step(cx, window, |window, cx| window.press("enter", cx));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "s3-name-error"), "Enter a name");
        window.input("sub", cx);
        window.press("enter", cx);
    });
    wait_rows(cx, window, &["sub/", "b.txt", "big.bin"]);
    bucket.put("in/sub/x.txt", b"x");
    step(cx, window, |window, cx| window.click(row(0), cx));
    step(cx, window, |window, cx| window.click("s3-delete", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "s3-delete-dialog") == "Delete sub/ and 2 objects in it?"
    });
    step(cx, window, |window, cx| window.click("s3-delete-tick", cx));
    step(cx, window, |window, cx| {
        window.click("s3-delete-confirm", cx)
    });
    wait_rows(cx, window, &["b.txt", "big.bin"]);
    assert_eq!(bucket.keys(), ["in/b.txt", "in/big.bin"]);
}

/// GPUI hovers nothing after a key press, and a file drag from another app
/// does not end that: the drop was lost.
#[gpui_kit::test]
fn a_file_dropped_after_typing_uploads(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let bucket = Bucket::create("krust-drop", &[("a.txt", b"a")]);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), &bucket, false).window;
    wait_rows(cx, window, &["a.txt"]);
    let path = dir.path().join("dropped.txt");
    std::fs::write(&path, "dropped").unwrap();

    step(cx, window, |window, cx| window.press("down", cx));
    let mut position = Default::default();
    step(cx, window, |window, _| {
        position = window.find("s3-list").bounds().center();
    });
    let paths = ExternalPaths([path].into_iter().collect());
    // One step for each event, as the platform sends them.
    for event in [
        FileDropEvent::Entered { position, paths },
        FileDropEvent::Pending { position },
        FileDropEvent::Submit { position },
    ] {
        step(cx, window, |window, cx| {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
        });
    }
    wait_rows(cx, window, &["a.txt", "dropped.txt"]);
    assert_eq!(bucket.read("dropped.txt"), b"dropped");
}

/// A failed transfer says why and can run again; disconnecting while one
/// runs asks first.
#[gpui_kit::test]
fn a_failed_upload_retries_and_a_disconnect_asks_about_transfers(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let bucket = Bucket::create("krust-retry", &[("a.txt", b"a")]);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &bucket, false);
    let window = fixture.window;
    let local = tempfile::tempdir().unwrap();
    let path = local.path().join("late.txt");
    let job = upload_of(&bucket, &path);
    cx.update(|cx| {
        fixture.state.activity.update(cx, |activity, cx| {
            activity.add(&ConnectionId::new("c-s3"), &bucket.client, vec![job], cx)
        })
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, ("activity-item", 1u64)) == "late.txt: Failed"
    });
    std::fs::write(&path, "late").unwrap();
    step(cx, window, |window, cx| {
        window.click(("activity-retry", 1u64), cx)
    });
    wait_rows(cx, window, &["a.txt", "late.txt"]);

    // Enough data that it is still on its way.
    std::fs::write(&path, vec![7; 300 << 20]).unwrap();
    let mut job = upload_of(&bucket, &path);
    job.size = 300 << 20;
    job.key = "slow.bin".into();
    cx.update(|cx| {
        fixture.state.activity.update(cx, |activity, cx| {
            activity.add(&ConnectionId::new("c-s3"), &bucket.client, vec![job], cx)
        })
    });
    step(cx, window, |window, cx| window.click("disconnect", cx));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "discard-dialog"), "Stop 1 transfer?");
        window.click("discard-confirm", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, cx| {
        window.try_find("s3-browser").is_none() && fixture.state.activity.read(cx).active(None) == 0
    });
    let (client, name) = (bucket.client.clone(), bucket.name.clone());
    let started = std::time::Instant::now();
    loop {
        let (client, name) = (client.clone(), name.clone());
        let left =
            block(async move { client.unfinished_uploads(&name, "slow.bin").await }).unwrap();
        if left == 0 {
            break;
        }
        assert!(started.elapsed() < LIVE_WAIT, "parts were left behind");
    }
    assert_eq!(bucket.keys(), ["a.txt", "late.txt"]);
}

fn upload_of(bucket: &Bucket, path: &Path) -> app::activity::Job {
    app::activity::Job {
        direction: app::activity::Direction::Upload,
        bucket: bucket.name.clone(),
        key: "late.txt".into(),
        path: path.to_owned(),
        size: 4,
    }
}

#[gpui_kit::test]
fn a_delete_and_a_new_folder_show_after_their_window_closed(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let bucket = Bucket::create("krust-tog", &[("a.txt", b"a"), ("b.txt", b"b")]);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &bucket, false);
    let main = fixture.window;
    let tab = ElementId::from(SharedString::from(format!("tab:{}/", bucket.name)));
    wait_rows(cx, main, &["a.txt", "b.txt"]);

    menu(cx, main, tab.clone(), "Move to new window");
    let second = popped_one(cx, &fixture).window;
    step(cx, second, |window, cx| window.click(row(0), cx));
    step(cx, second, |window, cx| window.click("s3-delete", cx));
    common::settle(cx, second, LIVE_WAIT, |window, _| {
        let confirm = window.try_find("s3-delete-confirm");
        confirm.is_some_and(|confirm| confirm.disabled() != Some(true))
    });
    leave_before_the_answer(cx, second, "s3-delete-confirm");
    wait_rows(cx, main, &["b.txt"]);

    menu(cx, main, tab, "Move to new window");
    let second = popped_one(cx, &fixture).window;
    step(cx, second, |window, cx| window.click("s3-new-folder", cx));
    step(cx, second, |window, cx| window.input("made", cx));
    leave_before_the_answer(cx, second, "s3-name-create");
    wait_rows(cx, main, &["made/", "b.txt"]);
}
