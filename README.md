# ezds

ezds plays Nintendo DS games on your computer or Android phone. It is one small
program with nothing else to install, and it needs no BIOS or firmware files.
You bring the games: ezds does not come with any.

[![CI](https://github.com/c4lyp5o/ezds/actions/workflows/ci.yml/badge.svg)](https://github.com/c4lyp5o/ezds/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> **Few games have been tried yet.** Mario Kart DS, New Super Mario Bros. and
> Super Mario 64 DS play well on a phone, though none was played to the end.
> Expect some others that do not start or show faults. See
> [which games run](DEVELOPER.md#which-games-run).

## What it does

- **Both screens, your way.** One above the other or side by side, and on a
  phone held sideways with either one large.
- **Touch, microphone and lid.** The mouse or your finger is the stylus. A button
  blows into the microphone, and the menu closes the lid.
- **Works without a BIOS.** ezds does the work of the BIOS and the firmware
  itself.
- **Sharper 3D.** Your graphics chip can draw at 2 or 4 times the console's
  sharpness.
- **Speeds games up.** Fast-forward at 2, 4 or 8 times normal speed, for the
  slow parts.
- **Keeps your progress.** In-game saves are kept as you play. Save states
  freeze the game at any moment, and Android carries on where you left off.
- **Cheats.** Takes Action Replay DS codes.
- **Rewinds.** Hold a key to go back up to 15 seconds (on a computer).
- **Picture filters.** Sharp pixels, smoothed pixel art (Scale2x, xBR), AMD
  FSR 1, an old TV (CRT) or a composite cable (NTSC).
- **Keyboard, mouse, gamepad or touch.**

## Quick start

### What you need

- A computer with Windows 10 or 11, Linux from 2022 or newer (such as Ubuntu
  22.04 or Debian 12; on arm64 from 2024, such as Ubuntu 24.04), or macOS 11 or
  newer; or an Android phone with Android 8.0 or newer.
- A game: a ROM file (`.nds`, or a `.zip` with one inside) of a game you own.

### 1. Get ezds

Pick one:

- **[Windows](#windows)**
- **[Linux](#linux)**
- **[macOS](#macos)**
- **[Android](#android)**

#### Windows

1. Open the [latest release](https://github.com/c4lyp5o/ezds/releases/latest).
2. Download `ezds-vX.Y.Z-windows-x86_64.zip`.
3. Right-click the zip, choose **Extract All**, then **Extract**.
4. Open the new folder and double-click `ezds.exe`.

Windows may say *Windows protected your PC*, because ezds is not signed by
Microsoft. Click **More info**, then **Run anyway**.

#### Linux

This gets the latest release for your PC, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezds/releases/latest | sed 's|.*/v||')
NAME=ezds-v${VER}-linux-$(uname -m | sed 's/aarch64/arm64/')
curl -fsSLO https://github.com/c4lyp5o/ezds/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezds/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | sha256sum -c
tar xzf $NAME.tar.gz
./$NAME/ezds
```

You should see `ezds-v….tar.gz: OK`, then the ezds window.

Sound plays through your desktop's own player (`pacat`, `pw-cat` or `aplay`),
which most desktops already have.

#### macOS

This gets the latest release for your Mac, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezds/releases/latest | sed 's|.*/v||')
NAME=ezds-v${VER}-macos-$(uname -m)
curl -fsSLO https://github.com/c4lyp5o/ezds/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezds/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | shasum -a 256 -c
tar xzf $NAME.tar.gz
./$NAME/ezds
```

You should see `ezds-v….tar.gz: OK`, then the ezds window. On macOS, ezds
has no sound, no gamepads and no acceleration for now.

#### Android

1. On your phone, open the
   [latest release](https://github.com/c4lyp5o/ezds/releases/latest).
2. Tap `ezds-vX.Y.Z-android.apk` to download it.
3. Open the download. If Android asks, allow your browser to install apps.
4. Tap **Install**, then **Open**.

### 2. Start a game

On a computer:

1. Click **Choose a game...**.
2. Go to the folder with your games: **Enter** opens a folder, **Backspace**
   goes up one.
3. Choose a `.nds` or `.zip` file.

On Android:

1. Tap **+ Add a game...**.
2. Pick a `.nds` or `.zip` file from your phone.

You should see the game start. ezds remembers it, so next time it is in the
list.

Android keeps its own copy, so a game takes its full size on your phone. To get
the space back, open the menu and choose **Remove game**. Your saves stay.

Not working? See [Not working?](#not-working)

## Play

### On a computer

| Key | Does |
| --- | --- |
| Arrows | D-pad |
| Z / A | B / A |
| X / S | Y / X |
| Q / W | L / R |
| Enter | Start |
| Right Shift or Backspace | Select |
| Mouse | Touch screen: click, or hold and drag |
| B (hold) | Blow into the microphone |
| F | Speed: normal, x2, x4, x8 |
| Tab (hold) | Fast-forward, as fast as your computer goes |
| R (hold) | Rewind, up to 15 seconds |
| F2 | Next picture filter |
| F3 | Next screen layout |
| F4 | Acceleration: off, 2x, 4x |
| F5 / F9 | Quick save / quick load |
| F12 | Screenshot |
| Esc or P | Menu |

Menus take the arrows, Enter and Esc, or the mouse. **Controls** in the menu
lists every key.

A gamepad works without setup on Windows and Linux. The four face buttons sit
where they do on the console: B at the bottom, A on the right, Y on the left, X
at the top. LB and RB are L and R. Hold the left trigger to rewind and the right
one to fast-forward. **Back + Start** opens the menu. On Windows the gamepad
must work as an Xbox controller; many others have a switch or button for that.

### On Android

- **The D-pad, A, B, X, Y, L and R** play the game.
- **Your finger on the lower screen** is the stylus.
- **START** and **SELECT** are the console's own buttons.
- **>>** speeds the game up. Tap it again for x4, x8 and back to normal.
- **VIEW** moves the screens. You see it when you hold the phone sideways.
- **BLOW** blows into the microphone. You see it only in games that listen.
- **MENU**, or your phone's Back gesture, pauses the game.

A Bluetooth or USB gamepad works too, and the touch buttons hide while you use
it. Its triggers step the speed.

The first game you start shows **How to play**. It is in the menu if you want
it again.

### Arrange the screens

On a computer:

1. Press **F3**, or open the menu and choose **Screens**.
2. Do it again until you like it: **stacked**, **touch on top**, **side by
   side** or **touch left**.

On Android:

1. Hold the phone sideways.
2. Tap **VIEW** until you like it: **big top**, **big touch**, **side by side**
   or **stacked**. **Wide view** in the menu does the same.

You should see the screens move at once. ezds remembers your choice. A phone
held upright shows both screens at full width, with the buttons below.

### Blow into the microphone

Some games want you to blow, for example to put out a candle.

1. Hold **B** on a computer, or **BLOW** on Android.
2. Let go when the game has noticed.

ezds makes the sound of blowing itself: it never listens to your own microphone.
Games that want to hear words do not understand it.

### Close the lid

Some puzzles want you to close the DS and open it again.

1. Open the menu.
2. Choose **Close the lid**.

You should see the game stand still without sound. After two seconds the lid
opens by itself, and the game goes on.

## Speed up a game

Fast-forward makes the slow parts quick: walking, grinding, long intros.

1. Press **F** on a computer, or tap **>>** on Android.
2. Press or tap again to go from x2 to x4, then x8, then back to normal.

You should see the speed in the status bar (computer) or on the button
(Android). Sound is off while the game runs fast, and comes back at normal
speed. How fast it really gets depends on the game and your device.

## Save your progress

- **In-game saves.** Save inside the game, as on the console. ezds writes the
  save to a file within a few seconds.
- **Save states** freeze the whole game at one moment. Open the menu and
  choose **Save state**. **Load state** goes back to it. A computer has four
  slots per game; F5 and F9 use slot 1. Android has one per game.
- **Leaving Android keeps your place.** Next time, the game starts where you
  were.

### Get an in-game save back

Loading a state also brings back the in-game save of that moment. ezds keeps
the newer save it replaces. To get it back:

1. Open the menu.
2. Choose **Restore save**.

You should see the game start again, with the newer save. The two saves change
places, so choose it once more to go back. ezds keeps only the last save that a
state replaced. Rewinding past an in-game save undoes that save for good.

### Move your saves to another phone

On Android, one file can hold the saves, states and cheats of all your games.
Make one now and then, and always before you uninstall ezds.

1. Open the menu and choose **Change game**.
2. Below your games, tap **Export saves...**.
3. Choose where to keep the file, then tap **Save**. You should see *Saves
   exported*. The games themselves are not in it.
4. On the other phone, or after you install ezds again, tap **Import saves...**
   and pick the file. You should see *Saves imported*.
5. Add your games again. Each file needs the name that it had before.

Importing replaces the saves of the same games. **Restore save** in the menu
brings back the in-game save that was there; a replaced state is gone.

The file is a zip. The `.sav` files in its `saves` folder also work on a
computer: put them in [its folder](#where-your-files-are).

## Use cheat codes

ezds takes Action Replay DS codes such as `02001234 00000063`. Look for codes
for your exact game: a Japanese or European version often needs other ones.

1. Open the menu and choose **Cheats**, then **Add a code...**.
2. Type the code. On Android you can paste it. If a cheat has several lines,
   put them all in, one after the other.
3. Give it a name if you like. On a computer, type it after the code:
   `02001234 00000063 Infinite lives`.
4. Press **Enter**, or tap **Add**.

You should see it in the list with an `[x]`: it is on. Choose it to switch it
off or on. **Remove a code...** deletes one. Each game keeps its own list.

A cheat can break a game, or end up in its save. Save a state first. If the game
misbehaves, switch the cheat off and load that state.

## Change the picture

### Make the 3D sharper

1. Open the menu.
2. Choose **Acceleration** until it says **2x** or **4x**. On a computer, **F4**
   does the same.

You should see smoother edges on people and buildings at once. Your graphics
chip now does the 3D drawing. Flat pictures stay as they are, and picture
filters rest while it is on. If a game slows down at 4x, use 2x.

**Off** is the default. ezds then draws everything without the graphics chip,
and you see the console's own picture. Your save states work with every setting.
macOS does not have this yet.

### Use a picture filter

Open the menu and choose **Filter**, or press **F2** on a computer.

| Filter | Looks like |
| --- | --- |
| Sharp pixels | The game as drawn: square pixels. The default. |
| Scale2x | Rounder diagonals, still sharp. |
| xBR smooth | Smooth curves with clean edges. Best on 2D games. |
| FSR 1 (AMD) | AMD FidelityFX Super Resolution 1. Soft on 2D games. |
| CRT | An old TV: scanlines and a slight glow. |
| NTSC composite | A composite cable: softer edges with colour fringes. |

On a computer, filters need a **Window size** of 1024x896 or larger.

## Where your files are

On a computer, everything is in one folder: `%LOCALAPPDATA%\ezds` on Windows,
`~/.config/ezds` on Linux and macOS. `<game>` is the game's full file name, for
example `game.nds`.

| File | Where |
| --- | --- |
| In-game saves | `saves/<game>.sav`, and `<game>.sav.replaced` for one that a state replaced |
| Save states | `states/<game>.1.state` to `<game>.4.state` |
| Cheats | `cheats/<game>.cheats`, a text file with one cheat per line |
| Screenshots | `screens/<game>-0.png` and up |
| Settings | `ui.conf` |

A game that you rename starts with an empty save. Give its files the new name
too.

Android keeps your games and saves inside the app. Uninstalling ezds deletes
them, so [export your saves](#move-your-saves-to-another-phone) first.

## Not working?

| You see | Do this |
| --- | --- |
| *Windows protected your PC* | Click **More info**, then **Run anyway**. ezds is not signed by Microsoft. |
| macOS says ezds *cannot be opened* | You downloaded it with a browser. Run `xattr -d com.apple.quarantine ezds` in the ezds folder, or use the commands in [macOS](#macos). |
| *unsupported cartridge (DS mode required)* | The game is for the DSi only. ezds does not run those. |
| *invalid DS image size or CPU* or *truncated DS program* | The file is something else, or part of it is missing. Get a clean copy. |
| *zip: no .nds file inside* | The zip has no Nintendo DS ROM in it. Check what is in it. |
| *zip: the ROM inside is damaged (CRC mismatch)* | The zip is damaged. Copy it again. |
| A `.7z` or `.rar` does not appear | ezds does not read these. Unpack it first. |
| *Not a game this can run* (Android) | The same as the rows above. ezds does not keep the file. |
| The game stops at a black screen | The game does not run yet. |
| Gamepad does nothing on Windows | Switch it to its Xbox (XInput) mode. |
| The game does not hear you | ezds does not use your microphone. [Blow with a button](#blow-into-the-microphone) instead. |
| *No acceleration: …* | Your graphics chip or its driver cannot do this, or draws it wrong. The game goes on without. |
| Something is drawn wrong with acceleration | Set **Acceleration** to **off**. |
| A picture filter does nothing | Set **Acceleration** to **off**. On a computer, choose a larger **Window size** too. |
| *wrong game or state version* | The state is from another game or another version of ezds. Load your in-game save. |
| An in-game save is gone after **Load state** | [Get it back](#get-an-in-game-save-back). |
| *Not a code* | A code is made of pairs of eight digits from 0-9 and A-F. Check for an O in place of a 0, and for a missing line. |
| *Saves not imported* (Android) | The file is damaged or not from ezds. If it names no game, nothing was changed. Try another copy. |
| A cheat does nothing | The code is for another version of the game, or it only counts from the start: choose **Reset game**. |
| *Game save not written* | The disk is full, or ezds cannot write to [its folder](#where-your-files-are). Make room, then save in the game again. |
| *No sound: none of pacat, pw-cat, aplay works here* (Linux) | Install your desktop's sound tools, for example `sudo apt install pulseaudio-utils`. |
| Android: *App not installed* | An older ezds signed with another key is on the phone. [Export your saves](#move-your-saves-to-another-phone), uninstall it, then import them. |
| The game runs slowly | Choose **Sharp pixels**, or a smaller **Window size**. Then try **Acceleration** both on and off. |

Still stuck? [Open an issue](https://github.com/c4lyp5o/ezds/issues) with
the message you see.

## How it works

ezds is written from scratch in Rust: the console's two processors, its picture
and sound chips, its BIOS functions, and its own menus.
[DEVELOPER.md](DEVELOPER.md) covers building from source, the command line, how
the parts fit together and how accurate ezds is.

## Licence

MIT. See [LICENSE](LICENSE). The FSR 1 and xBR filters come from MIT-licensed
work; their notices are in [THIRD_PARTY.md](THIRD_PARTY.md), and those of the
Rust libraries inside in [THIRD_PARTY_CRATES.txt](THIRD_PARTY_CRATES.txt).

Nintendo DS is a trademark of Nintendo. ezds has nothing to do with Nintendo.
