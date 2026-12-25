# krust

A lightweight desktop data studio built with Rust and GPUI. It is planned to replace Beekeeper Studio for daily work on Postgres, MariaDB, Redis and S3. The full plan, decisions and UI spec are in [docs/plan.md](docs/plan.md). The screens are in `design.figcraft`.

## Status

krust currently supports Postgres, MariaDB (directly or through an SSH tunnel), and Redis. You can:

- create, edit, test and delete connections; passwords go to the OS keychain, never the config file;
- mark a connection as Production, which adds extra guards;
- browse schemas, databases and tables (with per-connection database filtering and Quick Open via `Ctrl+P` / `Ctrl+K`);
- scroll a million-row table, sort, filter per column type with `AND`, `OR` and groups, search text columns, count rows, and refresh with `Ctrl+R`;
- edit cells, add rows, and mark rows for delete, then review the SQL and apply it in one transaction;
- run queries and scripts in the SQL editor with focused database/schema selectors and catalog completions;
- browse, inspect, edit, and run commands against Redis keys (including binary values and non-UTF-8 key names);
- undo and redo pending row and structure changes;
- read and edit long text and JSON in a large editor, from a table cell or a Redis value;
- see the row behind a foreign key, and pick another one, from its cell;
- browse S3 buckets and folders, preview, upload, download and delete objects, and copy presigned URLs.

The "MVP status" and "Handover" sections of [docs/plan.md](docs/plan.md) list what is deferred and the open items.

## Run it

You need Windows, Rust through rustup (the toolchain is pinned to 1.100.1 in `rust-toolchain.toml`; run `rustup toolchain install 1.100.1` if the first build asks for it), and Podman for the dev databases.

```sh
# Start the dev databases and seed them on first run.
podman compose -f dev/compose.yaml up -d --build --wait

# Start the app.
cargo run -p app
```

In the app, add a Postgres connection with host `127.0.0.1`, port `15432`, user `krust`, password `krust-dev`, database `krust`. The seed has `type_matrix`, one row per common type, and `big_table`, 1,000,000 rows.

The first build takes 5 to 9 minutes. Later builds take about 20 seconds.

## Test

```sh
cargo test --workspace -j 2                   # unit tests and window tests, no database needed
KRUST_LIVE=1 cargo test --workspace -j 2      # also runs the tests against the dev databases
cargo test -p app --test window row_editing:: # run one window test module
cargo clippy --workspace --all-targets -- -D warnings
```

`bash dev/check.sh` checks that every dev database is up.

## Install

Each tagged release has installers on the GitHub Releases page. The builds are not signed yet.

- Windows: `krust_<version>_x64-setup.exe` installs into your user profile and needs no admin rights. `krust_<version>_x64_en-US.msi` installs for every user and needs admin rights. SmartScreen warns about an unknown publisher: choose "More info", then "Run anyway".
- macOS (Apple Silicon): open the `.dmg` and drag krust to Applications. The first time, right-click the app and choose Open, or allow it under System Settings, Privacy & Security.
- Linux: install the `.deb`, or make the `.AppImage` executable and run it.

The app checks GitHub once per start for a newer release and shows "Update available" in the status bar when there is one.

## Build the installers

[cargo-packager](https://github.com/crabnebula-dev/cargo-packager) builds them from `[package.metadata.packager]` in `app/Cargo.toml`. It builds the release binary first, and on first use downloads WiX and NSIS on Windows.

```sh
cargo install cargo-packager --version 0.11.8 --locked
cargo packager --release --formats wix,nsis   # Windows; dmg on macOS, deb,appimage on Linux
```

The installers land in `target/packages`. `.github/workflows/release.yml` builds all of them on a `v*` tag and attaches them to a draft release. Without pushing a tag, run the Release workflow by hand on `main` with `tag` set to `v` plus the workspace version (for example `v0.4.0`): it checks the version, creates the tag and builds the same draft release. `dev/perf.ps1` and `dev/perf-browse.ps1` measure start time, memory and page times of a build; the plan records the numbers from the dev machine.

## Layout

| Path | What it holds |
| --- | --- |
| `core/` | Package `krust-core`: data types, Postgres/MariaDB/Redis drivers, SQL building, the connection store. No UI. |
| `app/` | Package `app`, binary `krust`: the GPUI window, shell, connection dialog, table browser, row editing, SQL editor, and Redis view. |
| `dev/` | Compose file, seed SQL and check scripts for the dev databases. |
| `docs/` | The plan and screenshots of each step. |
| `spikes/s0/` | The throwaway GPUI spike that proved the stack. Nothing in it ships. |
