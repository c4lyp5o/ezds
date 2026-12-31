# Where the time goes

This was the split before the two changes that follow. Measured on 2026-12-30 on
an i5-6500T, release build, one thread, 200 frames of play or menus from a saved
state. A DS frame lasts 16.7 ms. Milliseconds per frame:

| Game | CPUs, DMA and geometry | 3D drawing | 2D and the rest | Total |
| --- | --- | --- | --- | --- |
| New Super Mario Bros. | 6.2 | 0.5 | 4.3 | 11.0 |
| Super Mario 64 DS | 5.9 | 7.1 | 2.9 | 15.9 |
| Mario Kart DS | 8.3 | 6.8 | 2.9 | 18.0 |
| Advance Wars: Dual Strike | 32.0 | 1.0 | 4.2 | 37.3 |
| Final Fantasy Tactics A2 | 7.4 | 6.0 | 3.7 | 17.2 |

Two changes followed on the same day:

- **Waiting loops are skipped.** `Probe` in `console.rs` watches each CPU for a
  short while after each line event. A CPU that returns to the same registers
  with no write that changed anything, and no read of a timer or a card, only
  repeats itself. It is parked until the next line event, an interrupt, or a
  change made by the other CPU.
- **3D is drawn in bands of 12 lines** on up to four threads. Pictures with
  fewer than 32 polygons stay on one thread.

Average frames per second over 300 frames from the same states:

| Game | Before | After |
| --- | --- | --- |
| New Super Mario Bros. | 86 | 81 |
| Super Mario 64 DS | 63 | 83 |
| Mario Kart DS | 54 | 67 |
| Advance Wars: Dual Strike | 26 | 61 |
| Final Fantasy Tactics A2 | 58 | 69 |

Another emulator was running on the machine during some of these runs. A later
run of the same code gave 57 to 76. Measure again on an idle machine.

New Super Mario Bros. draws little 3D and does not wait in loops, so it gains
nothing. Its small loss may be the cost of the watching or noise.

Frame 1200 of ten games, from power on with scripted input, was identical
before and after. So was frame 301 from the five states.

Sound came later that day. Over 150 frames from five states, two runs each, it
made no difference that could be told from noise.

Charging the CPUs for memory came last. From the same five states, 150 frames
took this much longer, without the time to load: New Super Mario Bros. 23%,
Final Fantasy Tactics A2 19%, Advance Wars 17%, Super Mario 64 DS 12% and Mario
Kart DS 7%. New Super Mario Bros. also runs 13% more ARM9 instructions a frame
than before. On the busy machine it ran at about 38 frames a second, down from
47. Slices of 16 clocks for each CPU, not 8, would win back about 4%.

## Drawing on its own thread

`drawing.rs` now does all 2D and 3D drawing on a thread that keeps its own copy
of video memory. The console sends the pages that changed and each line's
registers, in order. A display capture comes back when line 191 is done, so a
program that reads it sooner sees the old picture. Ten games gave the same
state after 700 frames as with one thread, byte for byte.

Timers now move on in one calculation, not tick by tick. A sleeping CPU can wake
a few clocks earlier or later for it. In nine of the ten games nothing changed.
In Phantom Hourglass 22 bytes around the ARM7's stack did, and the picture did
not. Runs still repeat exactly.

Frames per second over 150 frames from the same states, without loading:

| Game | Before sound and timing | Now, with both |
| --- | --- | --- |
| New Super Mario Bros. | 48 | 47 |
| Super Mario 64 DS | 105 | 176 |
| Mario Kart DS | 45 | 54 |
| Advance Wars: Dual Strike | 143 | 242 |
| Final Fantasy Tactics A2 | 64 | 103 |

New Super Mario Bros. and Mario Kart DS (partly loading here) are still short
of 60. Both wait for the ARM9 interpreter: some 310,000 to 340,000 steps a
frame at 45 to 60 ns. New Super Mario Bros. also spends 4 ms a frame on
geometry commands, sent in 337 display lists. These were tried and do not
matter: stepping timers one tick at a time (2%), rebuilding the video memory
maps on each timer write (nothing), and watching for waiting loops (3%). What
is left is a faster interpreter, such as decoded blocks, or a JIT.

## A faster interpreter

Measured on the same machine later on 2026-12-30, release build, 300 frames,
best of three runs, without loading. Milliseconds a frame:

| Scene | Before | After |
| --- | --- | --- |
| New Super Mario Bros., start of World 1-1 | 8.9 | 6.2 |
| Mario Kart DS, in a race | 13.8 | 10.7 |
| Super Mario 64 DS, title | 13.5 | 9.4 |
| Advance Wars: Dual Strike, campaign map | 5.5 | 5.5 |
| Final Fantasy Tactics A2, opening text | 4.4 | 4.4 |

- **A table of handlers.** `dispatch.rs` has one small function for each kind of
  instruction, chosen by bits 20-27 and 4-7 (Thumb: 6-15). The ARMv5 checks are
  settled when it is built.
- **Short paths to memory.** `Bus::quick` reaches main memory and the memory
  inside the CPUs. `Memory::map_tcm` works out where the latter is only when
  CP15 changes.
- **Timers are only looked at** when both CPUs are asleep or busy.

Decoded blocks were not built. Decoding is now one table lookup, and
instructions are still read from memory each time, so nothing has to be dropped
when code is written. Inlining `step` made no difference.

Ten games gave the same state, picture and sound after 1200 frames from power
on, byte for byte. So did the five scenes above after 300.

In the same samples the main thread had 4.4 ms of work a frame in New Super
Mario Bros. (7.3 before) and 7.5 in Mario Kart DS (10.6 before). `gx.rs` itself
was 8% and 15% of that, not counting the DMA and bus writes that feed it.

### Geometry commands

These came next. The whole path, with the DMA and bus writes that feed it, took
0.40 ms a frame in New Super Mario Bros. and 1.46 in Mario Kart DS, not the 4 ms
found before. Now it takes 0.23 and 0.94. Mario Kart DS went from 10.5 to 9.9 ms
a frame in all; the other scenes hardly changed.

- DMA to the FIFO has a loop of its own in `dma.rs`.
- Parameters and times of commands are tables.
- A polygon in full view is not clipped, and small ones find their front in 64
  bits.

The same checks passed, and so did 40 seconds of a race. What is left is spread
thin: matrices, vertices and the queue of times.

To make the first two scenes again, run from power on. Each press is held for
six frames, from the frame given:

- New Super Mario Bros.: A at 300, Start 500, A 700, 850, 1000, 1150, Start
  1520, A 1610, Start 1700, A every 90 from 1790 to 2510, Right 2850 (11
  frames), A 2950, 3050. Save at 3320.
- Mario Kart DS: A every 200 from 400 to 1200, then every 90 from 1520 to 2510.
  Save at 2800.

These are averages. Slowest frames and phones have not been
measured. If a phone is too slow, a JIT is the next step: `../ezps2/src/jit`
has assemblers and executable memory for x86-64 and ARM64. 2D drawing, at 3 to
4 ms, could also move to another thread.

## Mixing the finer picture

Measured on 2026-12-31 at 4x, over 200 frames of play, while other programs ran.
Milliseconds a frame to mix 3D with the 2D layers, without the graphics chip's
own time:

| Scene | Before | After |
| --- | --- | --- |
| Super Mario 64 DS, outside the castle | 9.6 to 11.7 | 3.3 |
| New Super Mario Bros., start of World 1-1 | 10.0 | 4.2 to 4.7 |

- Lines are drawn on several threads, up to 48 at a time.
- A line with nothing finer in it is drawn once and copied.
- What is behind solid 3D is no longer worked out.

Without the threads it was about 7.6 and 8.0. The time that a phone's graphics
chip takes, and the wait for its picture, have not been measured.
