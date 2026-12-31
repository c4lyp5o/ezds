# ezds architecture

What each part owns, what it promises the others, and why it is built that way.
[DEVELOPER.md](../DEVELOPER.md) has how to build and test.

## The module contract

Each hardware block owns its state and has a small set of operations. The
machine is the only place that connects the blocks:

- `cartridge`: the two programs that a ROM's header names, one per processor,
  and an explicit error for an image that cannot run.
- `arm7`: the ARM7TDMI in ARM and Thumb state through an `ArmBus` trait. Tests
  give it a bus of their own. `arm9` adds the ARMv5TE instructions, and
  `dispatch` the tables that lead from an instruction to its function.
- `machine`: `Memory`, which holds everything on the bus, and `Bus`, one
  processor's view of it: the memory map, the ARM9's own memory (TCM), CP15,
  wait states, interrupts, IPCSYNC and the FIFOs between the two.
- `dma`, `timer`, `math`: four DMA channels and four timers for each processor,
  and the ARM9's divide and square-root unit.
- `vram`: the nine banks, and what each is mapped to.
- `ppu`: the two 2D engines, and display capture.
- `gx`: the geometry engine: matrices, lighting, clipping, the lists of
  polygons, and the time its commands take. `raster` draws those lists.
- `drawing`: the thread that draws, with a copy of what pictures are made from.
- `accel`: what ezds asks of a real graphics chip. `hard` answers it with
  OpenGL and `glcontext` makes a context without a window. Both need the
  feature `gl`.
- `sound`: 16 channels, the mixer, and the two capture units.
- `bios`: what the BIOS does for a game, in Rust.
- `spi`: the ARM7's serial bus, with the firmware's settings, the power chip and
  the touch screen. `rtc` is the clock chip.
- `card`, `backup`: reading the game card, and the save chip on it.
- `console`: `Console`, the whole machine, and the only interface that the
  command line, the window and the Android app use.
- `state`, `rewind`: save states, and the snapshots rewind steps back through.
- `cheat`: Action Replay DS codes, and a game's list of them.
- `frame`, `video`, `fb`, `layout`: the finished picture, the filters, the
  `0x00RRGGBB` surface that menus draw on, and where the two screens go.
- `pace`: holding the game to its own speed or to the screen's refresh, and the
  fast-forward speeds.
- `ui`: the launcher, browser, pause menu and settings. `App` has no window in
  it, so tests drive it; `run` gives it one. Only `app` and `gamepad` need
  `--features window`: the Android app uses the rest.

## The clock

Everything counts bus clocks of 33.5 MHz, in `Memory::tick`. The ARM9 works at
twice that. `Console::run_frame` goes through 263 lines of 2,130 clocks, each in
two parts: the line, and its horizontal blank. 192 lines are visible.

Within a part the processors take turns of `SLICE`, 8 bus clocks. `Memory::busy`
has the clocks for which each is still busy: every fetch, read, write and DMA
unit adds to it. When both are asleep or busy, the clock goes straight to the
next moment something can happen.

### Sleep

A game sleeps when the lid closes. Then everything stands still, not only the
ARM7 that asked for it: `Console::run_frame` counts the frame, makes silence and
keeps the last picture, until the ARM7 gets an interrupt it wants. With the ARM9
awake, Mario Kart DS went to sleep twice and never came back.

The lid and blowing are held like buttons, as bits of `Console::set_pad`. The
noise comes from the clock, so runs still repeat.

### Waiting loops

Programs spend much of their time in a short loop, waiting. `Probe` watches each
processor for a short while after each part of a line. One that comes back to the
same registers, and changed nothing and read no timer or card meanwhile, only
repeats itself. It is parked until the next part of a line, an interrupt, or a
change made by the other processor.

**Whatever a waiting processor could notice must count as a change**, or it
sleeps through it.

## The picture

The console does not draw. It sends the drawing thread the pages of video memory
that changed, then each line's registers, in order. So the picture does not
depend on how the threads run.

With acceleration, lines wait and are drawn up to 48 at a time on several
threads. Each brings its own registers. Those that wait are drawn before
anything else changes, such as a page of video memory, and lines of a display
capture are drawn one by one.

One thing comes back: a display capture, which writes into video memory. The
console waits for that at line 191. A game that reads it sooner sees the old
picture.

The geometry engine hands over its polygons at the vertical blank. `raster` draws
them in bands of 12 lines on up to four threads. It is the reference, and what a
game can read back always comes from it.

### On a graphics chip

`accel::Renderer` has two operations: start on a picture from the polygons, the
registers and video memory, and wait for it. `hard` draws it 2 or 4 times finer
each way. The chip works while the drawing thread goes on, and the thread waits
for the result when it draws the first lines. `ppu` then mixes it with the 2D
layers.

Games with 3D on both screens draw them in turns and show a capture of the one
that waits. `Kept` remembers the finer dots of a capture by their place in video
memory, so both screens stay sharp.

[Acceleration notes](notes/acceleration.md) has the shaders, and how the result
differs from the software drawing.

## Starting without a BIOS

`Console` puts both programs where the header says, fills in what the firmware
would have left in memory, and starts them. `bios` answers the software
interrupts in Rust.

Two rules follow:

1. **Nothing comes out of a BIOS or firmware.** The code is ezds's own, and the
   firmware's settings are made up from its documented fields.
2. **A game's own handlers still run.** Interrupts go through the BIOS's calling
   convention, and functions that unpack data call back into the program.

## Save states

Each block writes its fields with `state::Writer` and reads them back with
`Reader`, which checks every length. A state starts with a magic that has a
version in it, `EZDS10`, and the ROM's CRC-32. A broken state changes nothing:
`Console::load` replaces the console only when all of it has been read. Versions
back to `EZDS03` load, with defaults for what they do not have.

The save chip is in a state, so loading one brings the in-game save of that
moment back. States from before `EZDS07` leave the save as it is. The save that
is replaced is kept beside the save file, and "Restore save" changes the two.

A state is the same with and without acceleration, except for the picture that
is stored in it.

`Rewind` takes snapshots and keeps up to 15 seconds of them. Only the newest is
whole. Each older one is the bytes in which it differs from the next.

## Decisions

| Decision | Why |
| --- | --- |
| BIOS functions in Rust, no BIOS or firmware file | You can play with nothing but your game |
| An interpreter, not a recompiler | It is fast enough for the games tried on a phone, and it runs the same everywhere |
| Drawing on a thread of its own | It takes the drawing off the processors' time without changing the result |
| Software drawing by default | It gives the same bytes on each computer, and needs no driver |
| Captures always from the software drawing | Games run the same with every setting |
| A state brings its save back | A game may keep two saves and take the one with the higher count. After an old state, its next save could lose against a newer one on the chip |
| Caches are not modelled | Main memory is as fast as the ARM9's own instead. See [timing notes](notes/timing.md) |
| The default build has no window | Tests and scripts need no GUI libraries |

## Scope

Nintendo DS games for one player, with buttons, the touch screen, blowing and
the lid. [Known gaps](../DEVELOPER.md#known-gaps) lists what is missing.
