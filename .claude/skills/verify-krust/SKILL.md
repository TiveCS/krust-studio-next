---
name: verify-krust
description: Drive the real krust desktop app on Linux the way a user does (mouse, keyboard, clipboard, file drop) and prove a change works. Use after changing anything a user sees or presses in krust, to reproduce a UI bug, or to take docs/screens screenshots. Covers row editing, copy, the SQL editor, Redis keys and S3 objects.
---

# Verify krust

`scripts/krustctl` starts a private copy of the real app and drives it by the accessible names of its controls. It has its own X display, D-Bus, keychain, home and config folder, so it never touches the user's connections, keyboard or mouse.

Use it together with the window tests in `app/tests/window/`. They are faster and run in CI. This finds what they cannot see: real focus, a real clipboard, a real drag and drop, and crashes that need assistive technology connected.

It runs on Linux with X11 only: a cloud container, or WSL. It does not prove anything about Windows or macOS. Say so in the report when the change touches the clipboard, file pickers, focus or drag and drop.

Commands below assume the repository root and:

```bash
export PATH="$PWD/.claude/skills/verify-krust/scripts:$PATH"
```

## Launch

1. Tools, once per machine:

```bash
apt-get install -y xvfb openbox xdotool xclip imagemagick dbus-daemon gnome-keyring libsecret-tools mesa-vulkan-drivers at-spi2-core python3-gi gir1.2-atspi-2.0 gir1.2-gtk-3.0
```

2. The dev databases. Use `podman compose` where there is no docker. In a cloud container start the daemon first (`dockerd &`). The recipes do not need the bastion, whose image build needs Alpine's package mirror.

```bash
docker compose -f dev/compose.yaml up -d --wait postgres mariadb redis minio
```

The first start seeds a million rows, and `--wait` returns when the seed is done.

3. The app. Build again after every source change.

```bash
cargo build -p app
krustctl up
```

`up` returns once krust shows its controls. The connections `verify-postgres`, `verify-mariadb`, `verify-redis` and `verify-s3` are saved, with their passwords in the private keychain. `krustctl up --empty` starts with none, as on a first run.

For two runs side by side give each a name: `KRUST_VERIFY_RUN=second krustctl up`, with the same variable on every later command. The dev databases are shared, so two runs must not drive the same recipe.

## Doctor

```bash
krustctl doctor
```

Run it first when anything looks off. It checks that the run's processes live, that krust is this checkout's build and newer than the sources, that the accessibility tree answers, and that the dev databases listen. When krust has crashed, every other command says so with the panic, and saves the log as `crash.log` in the evidence folder.

## Drive

```bash
krustctl tree                                  # every control on screen: role, name, [selected]
krustctl tree --match undo                     # only names that contain "undo"
krustctl click "Review & apply"                # by exact name; waits up to 10 s for it
krustctl click beta --role "table cell"        # when a name appears twice
krustctl click Delete --nth -1                 # the last match: the button of an open dialog
krustctl click verify_rows --role "tree item" --right
krustctl click alpha --role "table cell" --double
krustctl click b.txt --role "table row" --hold ctrl
krustctl drag "name 1" --onto "note 3" --role "table cell"  # or --by 0 200, and --shot
krustctl key ctrl+z                            # xdotool key names: Return, Escape, Delete, Prior
krustctl type "select 1"
krustctl wait "2 changes"                      # and --gone, --part, --timeout 40
krustctl drop Objects ./a.txt ./folder         # a real drag from another window
krustctl drag "Query 1" --to right             # a tab to an edge; also bottom, out, --onto "Query 2"
krustctl tree --window "krust · Window 2"      # one of several windows; also click, wait, shot, drag
krustctl close --window "krust · Window 2"     # its close button
krustctl restart --kill                        # a crash, then krust again on the same config
krustctl clip --is gamma                       # read the clipboard, and fail unless it is this
krustctl pg "select count(*) from t" --is 3    # ask the database past krust; also `redis` and `s3`
```

Print `tree` to learn the names on a new screen. Do not click by pixel.

[features/README.md](features/README.md) maps the features. Each file there is also a script:

```bash
krustctl recipe edit-rows
```

## Evidence

Everything goes to `target/verify/<run>/`, which git ignores: `krustctl shot <label>` (PNG), `krustctl tree --save <label>`, `<feature>.transcript.txt` from a recipe, and `crash.log`. `cargo clean` deletes `target`, so copy what must stay. Screenshots for a PR go to `docs/screens/<pr>-*.png`.

A proof has:

- The path a user takes. `krustctl pg` sets up and checks data. It never stands in for the click under test.
- The action and the state after it, not only the last screen.
- The effect outside krust: the row by `krustctl pg`, the key by `krustctl redis`, the object by `krustctl s3`.
- For a bug fix, the same steps failing on the build without the fix.

## Cleanup

```bash
krustctl down
```

It ends the processes that this run started, by their recorded pid and start time, and removes `/tmp/krust-verify/<run>`. Evidence stays. Each recipe drops its own table, key or bucket at its end. After a recipe that failed, run its last step by hand.

Stop the dev databases only if you started them: `docker compose -f dev/compose.yaml stop`.
