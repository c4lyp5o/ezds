# AGENTS.md

Guidance for AI coding agents working on ezds, one of the ez* apps. Humans:
[DEVELOPER.md](DEVELOPER.md) has the same commands with more context.
[HANDOFF.md](HANDOFF.md) has where the work stands and what comes next.

## Ground rules

1. **No commits, pushes, PRs, tags, releases or deploys without the owner's explicit OK.** Patch, test, report.
2. **Never print, log or commit secrets.** No keys, passwords or tokens in code, fixtures, logs or commit messages.
3. **Never report a check as passing unless you ran it.** Quote the real output; a skipped check is not a pass.
4. **Never commit a game ROM**, or a picture, sound or save state made from one. Tests build their own tiny ROM images. The owner's games are in `../ezds-roms`, outside the tree.
5. **Prove a regression test catches the bug.** Undo the fix, watch the test fail, restore it.

## Branches and releases

- The repository is local so far: there is no remote.
- `development` is the integration branch; `master` is released code. Branch from `development` (`feat/…`, `fix/…`, `chore/…`). There is no `main`, `dev` or `staging`.
- Conventional Commits (`fix(ppu): …`) with a body that says why. User-visible changes get a line under `## [Unreleased]` in `CHANGELOG.md`.
- Release (only with the owner's OK): the steps in [DEVELOPER.md](DEVELOPER.md#release). The version lives in `Cargo.toml`.

## This repo

- Rust, edition 2024. `src/` is one crate (library and `ezds` program), modules per hardware block; only `machine` connects them. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has the contracts and the decisions behind them; change it with the code.
- The gate, before every commit:

  ```bash
  cargo test && cargo test --features window
  cargo clippy --all-targets -- -D warnings && cargo clippy --all-targets --features window -- -D warnings
  (cd android && cargo test && cargo clippy --all-targets -- -D warnings && cargo clippy --target aarch64-linux-android -- -D warnings)
  ```

- The default build is headless with no GUI dependencies; the window is behind `--features window`. Keep it that way. `ui` itself is always built: the Android app uses its drawing, settings and sound.
- The BIOS functions (`src/bios.rs`) and the firmware settings (`src/spi.rs`) are ezds's own work. Never copy code or tables out of a BIOS or firmware.
- Runs repeat exactly: the same inputs give the same bytes. A speed change must leave save states byte-identical with the old build, in several games.
- Drawing is on a thread of its own with its own copy of video memory. The console must send it whatever changes, or the picture is wrong.
- When a field in a save state changes, raise the version in `src/console.rs` and keep reading the older ones (back to `EZDS03`).
- A state holds the in-game save, so loading one brings the old save back, unlike in ezps. The front ends must use `Console::load_keeping`, which keeps the save that is replaced for "Restore save".
- Acceleration (`accel`, `hard`): software drawing is the default and the reference. What a program can read back always comes from `raster`. The test in `hard.rs` prints "skipped" and passes on a computer without OpenGL: that is not a pass.
- The front ends (command line, window, Android) talk to `Console` (`src/console.rs`).
- `android/` is its own Cargo workspace. `android/src/app.rs` has no Android in it, so test there.
- Files: `saves`, `states`, `screens` and `cheats` in `%LOCALAPPDATA%\ezds` or `~/.config/ezds`, never next to the ROM.
- Speed claims come from the same saved states, on an idle machine, side by side with the old build. See [speed notes](docs/notes/speed.md).
- The app is named `ezds`, lowercase, in UI and docs. `ez3ds` is another project.
- Docs follow the ez writing style: talk to "you", task-titled sections, numbered steps that start with a verb, "You should see …", troubleshooting as a table. `README.md` is for players; build, internals and measurements go in `DEVELOPER.md`.
