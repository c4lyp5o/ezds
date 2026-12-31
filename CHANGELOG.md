# Changelog

## [Unreleased]

## [1.0.0] - 2026-12-31

First release: a Nintendo DS emulator for Windows, Linux, macOS and Android,
written from scratch.

### Games

- `.nds` files, or a `.zip` with one inside. No BIOS or firmware file is needed.
- In-game saves on EEPROM, FRAM and flash chips.
- The console's clock follows your computer's or phone's.
- Mario Kart DS, New Super Mario Bros. and Super Mario 64 DS were played on a
  phone. Few others were tried.
  [DEVELOPER.md](https://github.com/c4lyp5o/ezds/blob/master/DEVELOPER.md#which-games-run)
  has the details.

### Play

- **Computers:** a launcher with your recent games, a file browser, and menus
  that take the keyboard, the mouse or a gamepad. The mouse is the stylus. Four
  ways to arrange the screens.
- **Android** (8.0 or newer): touch controls, your finger as the stylus,
  gamepads, and the game carries on where you left off. Four ways to arrange the
  screens with the phone sideways.
- **Acceleration**: a switch in the menu (F4 on a computer) that lets the
  graphics chip draw 3D, 2 or 4 times as sharp. Off is the console's own
  picture.
- **Microphone and lid:** hold B on a computer or **BLOW** on Android to blow, and
  choose **Close the lid** in the menu for games that ask for it.
- In-game saves are written within seconds. Save states freeze a game at any
  moment: four slots a game on computers, one on Android.
- **Restore save** brings back an in-game save that a save state replaced.
- **Remove game** on Android deletes a game from the phone and keeps its saves.
- **Export saves** and **Import saves** on Android put the saves, states and
  cheats of all your games in one file, and take them back.
- Cheats: Action Replay DS codes, with a list for each game.
- Speed x2, x4 and x8. On computers, hold Tab for full speed and R to rewind up
  to 15 seconds.
- Picture filters: Scale2x, xBR, FSR 1, CRT and NTSC composite.
- Screenshots on computers.

### Accuracy

- The processor passes its sample of 900 SingleStepTests ARM7TDMI vectors, 0
  failed.

### Command line

- Run a game without a window and write its picture (PNG), sound (WAV), in-game
  save or save state. The same inputs give the same bytes. `ezds --help` lists
  every option.

### Not there yet

- No sound, gamepads or acceleration on macOS.
- DSi games, and `.7z` files.
- Your own microphone, Wi-Fi and the slot for Game Boy Advance games.
- The console's own edge smoothing.
