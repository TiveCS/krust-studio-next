//! The update check against the real GitHub API: TLS with the system's
//! roots, the headers GitHub requires, and the JSON it sends.

use std::env;

use krust_core::update::{UpdateError, Version, latest_release};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to ask the GitHub API");
    }
    live
}

#[tokio::test]
async fn reads_the_latest_release_of_a_public_repo() {
    if !live() {
        return;
    }
    // ripgrep tags its releases `x.y.z`, without a `v`.
    let release = latest_release("https://api.github.com/repos/BurntSushi/ripgrep/releases/latest")
        .await
        .expect("GitHub answers with ripgrep's latest release");
    eprintln!("read {release:?}");
    assert!(
        release.version
            >= Version {
                major: 14,
                minor: 0,
                patch: 0
            },
        "{release:?}"
    );
    assert!(
        release
            .page
            .starts_with("https://github.com/BurntSushi/ripgrep/releases/"),
        "{release:?}"
    );
}

#[tokio::test]
async fn a_repo_without_releases_is_an_error() {
    if !live() {
        return;
    }
    let missing = latest_release(
        "https://api.github.com/repos/BurntSushi/no-such-repo-for-krust/releases/latest",
    )
    .await;
    eprintln!("read {missing:?}");
    assert!(
        matches!(missing, Err(UpdateError::Request(_))),
        "{missing:?}"
    );
}
