# krust

A lightweight desktop data studio built with Rust and GPUI. It is planned to replace Beekeeper Studio for daily work on Postgres, MariaDB, Redis and S3. The full plan, decisions and UI spec are in [docs/plan.md](docs/plan.md). The screens are in `design.figcraft`.

## Status

The MVP is on the `mvp` branch and covers Postgres only. You can:

- create, edit, test and delete connections; passwords go to the OS keychain, never the config file;
- mark a connection as Production, which adds extra guards;
- browse schemas and tables, and open a table in a tab;
- scroll a million-row table, sort, filter per column type, search text columns, and count rows;
- edit cells, add rows, and mark rows for delete, then review the SQL and apply it in one transaction.

MariaDB, Redis and S3 appear in the connection dialog as "Soon". The "MVP status" section of the plan lists what is deferred and the known issues.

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
cargo test                     # unit tests and window tests, no database needed
KRUST_LIVE=1 cargo test        # also runs the tests against the dev databases
cargo clippy --all-targets -- -D warnings
```

`bash dev/check.sh` checks that every dev database is up.

## Try it on another machine

Build once, then copy one file. The other machine needs no Rust.

```sh
cargo build --release -p app   # writes target/release/krust.exe, about 33 MB
```

Copy `krust.exe` to the other machine and point it at any Postgres it can reach. `dev/perf.ps1` and `dev/perf-browse.ps1` measure start time, memory and page times. The plan records the numbers from the dev machine.

## Layout

| Path | What it holds |
| --- | --- |
| `core/` | Package `krust-core`: data types, the Postgres driver, SQL building, the connection store. No UI. |
| `app/` | Package `app`, binary `krust`: the GPUI window, shell, connection dialog, table browser and row editing. |
| `dev/` | Compose file, seed SQL and check scripts for the dev databases. |
| `docs/` | The plan and screenshots of each step. |
| `spikes/s0/` | The throwaway GPUI spike that proved the stack. Nothing in it ships. |
