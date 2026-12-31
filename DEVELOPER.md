# ezds developer guide

How to build ezds, test it, find your way around the code and cut a release.
[README.md](README.md) is for players.

## Build from source

You need [Rust](https://rustup.rs), the current stable release. On Linux you
also need the window libraries:

```bash
sudo apt install pkg-config libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxkbcommon-dev libwayland-dev
```

Build and start the window:

```bash
cargo build --release --features window
./target/release/ezds
```

`ezds --ui --rom game.nds` starts a game straight away.

Sound on Windows goes through WASAPI (`cpal`). On Linux it is piped to
`pacat`, `pw-cat` or `aplay`, so nothing is linked for it. macOS has no sound
yet. Android plays through `cpal`.

### Without a window

The default build has no window and no GUI libraries. It runs a game for a
number of frames and writes what it made:

```bash
cargo build --release
./target/release/ezds --rom game.nds --frames 600 --press START@300-305 --dump p.png --wav s.wav
```

The same inputs give the same bytes, every time. The console's clock starts at
noon on 2026-01-01 for that. Save states work here too:

```bash
./target/release/ezds --rom game.nds --frames 600 --save-state s.state
./target/release/ezds --rom game.nds --load-state s.state --frames 5 --dump p.png
```

### Android

You need the Android SDK with NDK 27, JDK 17 or newer, Gradle 8.14 and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk).

1. Add the Android targets and cargo-ndk:

   ```bash
   rustup target add aarch64-linux-android x86_64-linux-android
   cargo install cargo-ndk --locked
   ```

2. Build the APK:

   ```bash
   cd android
   gradle assembleRelease
   ```

You should see `BUILD SUCCESSFUL`. The APK is
`android/app/build/outputs/apk/release/app-release.apk`. Gradle runs cargo-ndk
first, for 64-bit Arm phones and x86_64 emulators.

The APK is signed with your own key when `android/keystore.properties`
exists. It names the key file and its passwords, one per line:
`storeFile=/home/you/keys/upload.jks`, `storePassword=…`, `keyAlias=…`,
`keyPassword=…`. Without it the APK is signed with your debug key. Git
ignores both files.

### Command line

Without `--ui`, ezds runs without a window. A window build with no arguments
opens the launcher.

| Option | Does |
| --- | --- |
| `--rom PATH` | The game: a `.nds`, or a `.zip` holding one |
| `--frames N` | Frames to run (default 60) |
| `--press NAMES@FIRST-LAST` | Hold buttons from one frame to another, such as `A+UP@300-305`. Can be given again. Names: `A`, `B`, `X`, `Y`, `L`, `R`, `START`, `SELECT`, `UP`, `DOWN`, `LEFT`, `RIGHT`, and `BLOW` and `LID` for the microphone and a closed lid |
| `--touch X,Y@FIRST-LAST` | Hold the stylus on a point of the touch screen, 0-255 by 0-191. Can be given again |
| `--dump PATH` | Write the last frame, both screens, as a PNG |
| `--dump-scale N` | Upscale the `--dump` picture 1-8 times (default 1) |
| `--filter NAME` | Picture filter for `--dump`: `nearest`, `scale2x`, `xbr`, `fsr`, `crt` or `ntsc` |
| `--accelerate N` | Draw 3D on the graphics chip, 2 or 4 times finer; 0 is off. Needs `--features window` |
| `--wav PATH` | Write the sound as a stereo WAV, at the console's own rate |
| `--load-state PATH` | Load a save state before running (the ROM must match) |
| `--save-state PATH` | Write a save state after the last frame |
| `--load-ram PATH` | Load an in-game save before running |
| `--save-ram PATH` | Write the in-game save after the last frame |
| `--ui`, `--window` | Open the window (needs `--features window`) |
| `--version`, `--help` | Print the version, or the options |

`--press` and `--touch` count frames from power on, also after `--load-state`.

## Test

```bash
cargo test
cargo test --features window
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features window -- -D warnings
```

The Android app's logic is plain Rust and its tests run on any computer:

```bash
cd android
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --target aarch64-linux-android -- -D warnings
```

The tests build their own tiny ROM images, so no game is needed. Never commit a
game ROM, or a picture, sound or save state made from one.

The processor runs a sample of the
[SingleStepTests ARM7TDMI](https://github.com/SingleStepTests/ARM7TDMI) vectors
from `tests/data/arm7_sample.bin` (900 cases). Point `EZDS_ARM7_BIN` at a larger
fixture (`tools/arm7_to_bin.py` builds it) to run that:

```bash
EZDS_ARM7_BIN=arm7_full.bin cargo test --release --test arm7_sst
```

The tests in `hard.rs` compare the graphics chip with the software drawing. A
computer without OpenGL passes them over. To see whether they ran:

```bash
cargo test --features window hard:: -- --nocapture
```

If you see `skipped:`, nothing was tested. Set `EZDS_NEED_GL=1` to make that a
failure, as the CI does on Linux. [Acceleration
notes](docs/notes/acceleration.md#testing) has how to run it on Windows and
without a graphics driver.

To look at every screen of the front ends, with a game of your own:

```bash
EZDS_PREVIEW_ROM=game.nds EZDS_PREVIEW_OUT=folder cargo test --features window preview -- --ignored
(cd android && EZDS_PREVIEW_ROM=game.nds EZDS_PREVIEW_OUT=folder cargo test preview -- --ignored)
```

## How the code fits together

This is the short version. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has
what each part promises the others, and why.

| Module | Holds |
| --- | --- |
| `console` | `Console`: the whole machine, as the front ends see it, and the frame loop |
| `arm7`, `arm9` | The ARM7TDMI through a small `ArmBus` trait, and what the ARM946E-S adds |
| `dispatch` | Tables from an instruction to the small function that runs it |
| `machine` | One view of memory per processor, wait states, interrupts, the mailbox between the two |
| `dma`, `timer`, `math` | DMA, the timers, and the divide and square-root unit |
| `vram` | The nine banks of video memory and where they are mapped |
| `ppu` | Both 2D engines, a line at a time, and mixing 3D into the picture |
| `gx`, `raster` | The geometry engine, and the software 3D drawing |
| `drawing` | The thread that `ppu` and `raster` run on |
| `accel`, `hard`, `glcontext` | The same 3D on the computer's graphics chip; the last two behind the feature `gl` |
| `sound` | 16 channels, the mixer and the two capture units |
| `bios` | What the BIOS does for a game, written for ezds |
| `spi`, `rtc` | Firmware settings, power, the touch screen; the clock chip |
| `cartridge`, `card`, `backup` | Loading a game's two programs, reading its card, its save chip |
| `romzip` | Reading a ROM file, plain or from a zip (its own DEFLATE decoder and CRC-32) |
| `state`, `rewind` | Save states, and the snapshots rewind steps back through |
| `cheat` | Action Replay DS codes, and a game's list of them |
| `frame`, `video`, `fb`, `layout` | The finished picture, the filters, the surface menus draw on, where the screens go |
| `pace` | Holding the game to its speed or to the screen's refresh |
| `ui` | The menus and front end; `gamepad` and `app` behind `--features window` |

`android/` is a separate Cargo workspace and Gradle project.
`android/src/app.rs` is the whole app as a state machine with no Android in
it. `layout` places the screens and touch buttons, `overlay` draws them, `store`
keeps files, and `platform` is the Android side. `EzActivity.java` adds full
screen, the file picker, the cheat dialog and the Back button.

### Acceleration

`accel::Renderer` is what ezds asks of a graphics chip, and `hard` does it with
OpenGL: ES 3.0 through EGL on Android and Linux, 3.3 through WGL on Windows,
none on macOS. It has no window. The finished picture is read back and mixed
with the 2D layers.

It only makes the picture. What a game can read back always comes from the
software drawing, so games run the same. [Acceleration
notes](docs/notes/acceleration.md) has the differences.

### Timing

Everything counts bus clocks of 33.5 MHz. The ARM9 gets two clocks for each. The
two processors take turns of 8 bus clocks, and memory, DMA and geometry commands
cost them time. A processor that waits in a loop is parked until something it
could notice happens. [Timing notes](docs/notes/timing.md) has how the costs
were chosen.

### Save states

`Console::save` returns every part's fields, after a magic with a version in it
(`EZDS10`) and a fingerprint of the ROM, so a state never loads into another
game. The ROM itself is not stored. `Console::load` reads versions back to
`EZDS03`, and refuses cut-off, foreign or trailing data. The console then stays
as it was.

The save chip is in a state. Loading one brings the in-game save of that moment
back, and the front ends write it to the save file. They load with
`Console::load_keeping`, which first puts the save that is replaced in
`<game>.sav.replaced`. `Console::swap_backup` changes the two and starts the
game again.

The Android app exports saves, states, places and cheats as one zip
(`android/src/store.rs`), with the folders and names that they have in the app.
An import checks the whole zip before it writes anything. A place older than its
save is not exported: the import would make it the newer one.

## Which games run

ezds loads the two programs that a ROM names and starts them on its built-in
BIOS functions. A DSi-only game is refused. No other game is refused by name,
but few have been tried.

### Games tried

| Game | How far |
| --- | --- |
| Mario Kart DS | Races, on a phone at full speed. Its sound is good there |
| New Super Mario Bros. | World 1-1 cleared, and World 1-2 starts. Full speed on a phone, also at 4x |
| Super Mario 64 DS | The opening film, then walking outside the castle. No star yet |
| Advance Wars: Dual Strike | Mission 1 won: fights, enemy turns, capturing a city |
| Final Fantasy Tactics A2 | The story, then many turns of the first battle, with magic. Not won |
| Mario Party DS | Title screen, and it created its save |
| Kirby Super Star Ultra, Pokémon HeartGold | Their openings |
| Pokémon Platinum | Starts, and reads the right time from the clock |
| Phantom Hourglass | Its opening, then walking on the first island. No microphone or lid puzzle was tried yet |

### Accuracy

| Check | Result |
| --- | --- |
| SingleStepTests ARM7TDMI (the sample) | 900 cases, 0 failed |
| Graphics chip against the software drawing, made-up scenes | under 1 pixel in 1,000 differs |

Nothing has been compared with a real console yet. The ARM9's caches are not
modelled, so its timing is partly a guess.

### Known gaps

- The microphone hears only silence or blowing, which is noise that ezds makes.
- No Wi-Fi.
- No antialiasing. Mosaic sprites and pictures sent from main memory have tests,
  but the DMA that starts with the display and mosaics on rotated backgrounds
  have none. No game here is known to use any of them.
- A sound capture unit cannot add one channel to another. The bias level and
  the speaker's power bit do nothing.
- The clock's alarms never go off, and games cannot set the date.
- The divider and card reads give their results at once.
- Three BIOS functions are missing: SoftReset, and the ARM7's CustomHalt and
  GetBootProcs.
- One published cheat code has been tried: 99 lives in New Super Mario Bros.,
  which works.
- No DSi games. No `.7z` files.
- Acceleration has been tried on one phone, and there is none on macOS.
- ezds has not been built on macOS or Linux arm64.

## Speed

Milliseconds a frame on an i5-6500T from 2015, without a window, from a saved
state. A console takes 16.7.

| Scene | Milliseconds |
| --- | --- |
| New Super Mario Bros., start of World 1-1 | 6.0 |
| Mario Kart DS, in a race | 9.7 |
| Super Mario 64 DS, title | 9.2 |
| Advance Wars: Dual Strike, campaign map | 4.8 |
| Final Fantasy Tactics A2, opening text | 3.8 |

With 3D on the graphics chip, on an i7-9700 with its Intel UHD 630:

| Scene | Off | 2x | 4x |
| --- | --- | --- | --- |
| New Super Mario Bros. | 4.0-4.1 | 4.6-4.7 | 6.2-6.3 |
| Mario Kart DS | 5.7 | 6.3-6.4 | 10.3-10.5 |
| Super Mario 64 DS, title | 4.1-4.2 | 5.5-6.0 | 12.6 |

These are averages; nobody has measured the slowest frames, or a phone.
[Speed notes](docs/notes/speed.md) has what made the difference, what did not,
and how to make the scenes again.

## Release

ezds has had no release. Do these once, before the first:

1. Make the repository on GitHub and push `master` and `development`.
2. Set up Android signing with the four secrets named in
   `.github/workflows/release.yml`. Without them each APK gets a key of its own,
   and none installs over another.
3. Add the CI badge to `README.md`, and take out the note that there is no
   release.

Then, for each release:

1. Set the new version in `Cargo.toml` and `android/Cargo.toml`, then refresh
   the lockfiles:

   ```bash
   cargo update -p ezds --offline
   (cd android && cargo update -p ezds -p ezds-android --offline)
   ```

2. If a dependency changed since the last release, write its licence texts
   anew: `python3 tools/crate_notices.py`.
3. In `CHANGELOG.md`, move what is under `## [Unreleased]` to a new
   `## [X.Y.Z] - YYYY-MM-DD` section. It becomes the release notes.
4. Build every platform without publishing: run the **release** workflow by
   hand from the Actions tab, or:

   ```bash
   gh workflow run release.yml --ref master
   ```

5. When it passes, tag and push:

   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

You should see a release with Windows, Linux (x86_64 and arm64), macOS (Arm and
Intel) and Android files, plus `SHA256SUMS`.
