# krust: rules for coding agents

krust is a desktop data studio in Rust and GPUI for Postgres, MariaDB, Redis and S3. Read `docs/plan.md` before you change anything. It holds the decisions, the UI spec, every PR with its findings, and the "MVP status" list of open items. `README.md` explains how to build, run and test.

## Work

- Take the next PR from "Pull requests" in `docs/plan.md`. One PR is one change with its own evidence. Branch from the newest open branch, because the PRs stack (`mvp` → `p2-mariadb` → `mvp-fixes` → ...), and open the PR against that branch.
- When a PR lands, tick the boxes you verified in its plan section and add a short "<PR> findings" block: what was measured, deviations, gotchas, and what stays open. Keep the "MVP status" list current.
- Commit in small slices that each build and pass, so a cut-off loses nothing. Never push to `main` and never force-push.

## Build and test

- The toolchain is pinned to rustc 1.100.1 in `rust-toolchain.toml`. `gpui-kit` 0.13 does not build on older compilers.
- Before every commit run these:
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace -j 2`. Without `-j 2`, linking the GPUI test binaries in parallel can run out of memory on Windows (LNK1102).
- Live tests run only with `KRUST_LIVE=1` and need the dev databases. Start them with `podman compose -f dev/compose.yaml up -d --wait`, and check them with `bash dev/check.sh`. The ports and dev passwords are listed in `dev/compose.yaml`.
- A test that writes to a database creates its own scratch table and drops it. Never change the seeded `type_matrix` or `big_table`.
- Window tests use gpui-kit's test support (`app/tests/window/common/mod.rs`). They build into one test binary, `window`, because each test binary links GPUI again and its debug info takes ~300 MB (even with `line-tables-only` on dependencies in `Cargo.toml`). Add a new window test file as a module in `app/tests/window/main.rs`, not as a file directly under `app/tests/`. Run one file with `cargo test -p app --test window row_editing::`. When you need the real app, run it with `KRUST_CONFIG_DIR` set to a temp folder so the operator's connections stay untouched. Drive only the krust window, never the real mouse or keyboard. Save screenshots under `docs/screens/<pr>-*.png`.

## Code

- `core` (package `krust-core`) holds drivers and domain logic and has no UI types. `app` holds the GPUI views. Database work runs on the tokio runtime in `core` (`krust_core::spawn`) and returns to GPUI tasks.
- Depend on `gpui-kit = "=0.13.0"` only. It re-exports GPUI. Never add the `gpui` crate as well, because it pulls in a second, incompatible copy.
- Cell values travel as text. Filters and edits compile to parameterized SQL; user values never go into a SQL string, and identifiers go through the dialect's quoting function.
- Pending edits are keyed by primary key, never by row position.
- Passwords and keys go to the OS keychain through `core/src/connections`. They never go into `connections.json`, logs or test output.
- `Window::request_animation_frame` panics outside a draw; call it from `render`. gpui-kit `Label` ignores a parent's text color, so set the color on the label itself.
- UI: dark only, compact (28 px rows, 13 px text), using the Krust colors from the UI spec. Label every control in plain words.
