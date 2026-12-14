use std::env;

use krust_core::update::{UpdateError, Version, latest_release_with_token};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to ask the GitHub API");
    }
    live
}

/// CI sets `GITHUB_TOKEN`, because GitHub limits anonymous API calls per
/// address and CI runners share theirs.
fn token() -> Option<String> {
    env::var("GITHUB_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
}

#[tokio::test]
async fn reads_the_latest_release_of_a_public_repo() {
    if !live() {
        return;
    }
    // ripgrep tags its releases `x.y.z`, without a `v`.
    let release = latest_release_with_token(
        "https://api.github.com/repos/BurntSushi/ripgrep/releases/latest",
        token(),
    )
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
    let missing = latest_release_with_token(
        "https://api.github.com/repos/BurntSushi/no-such-repo-for-krust/releases/latest",
        token(),
    )
    .await;
    eprintln!("read {missing:?}");
    assert!(
        matches!(missing, Err(UpdateError::Request(_))),
        "{missing:?}"
    );
}
