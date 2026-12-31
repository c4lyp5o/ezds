# Timing

Each CPU has a count of clocks for which it is busy (`Memory::busy`). Every
fetch, read, write and DMA unit adds to it, in `Bus::charge` and its
neighbours in `machine.rs`. The ARM9 counts two clocks to a bus clock.

- **ARM7 costs** follow the documented wait states.
- **ARM9 costs** are partly a guess, since its caches are not modelled. With
  the caches on, main memory is as fast as the memory inside the CPU.
- **Geometry commands** take effect at once, but their documented times are
  added up. That gives the FIFO its level and its interrupts, holds up the CPU
  when 256 entries are waiting, and puts off a buffer swap that is not ready by
  the vertical blank.
- **The divider and game-card reads** still give their results at once.

## How the ARM9 costs were chosen

The opening movie of Kirby Super Star Ultra needs most of the CPU. With
unlimited speed, a new picture comes on nearly every frame. Changes of picture
in 50 frames, once the movie is under way:

| ARM9 costs | Changes |
| --- | --- |
| None: one clock an instruction | 50 |
| Cached read 3, cached write 2, video memory write 5 | 26 |
| Cached read 1, cached write 0, video memory write 5 | 40 |
| Cached read 0, lone video memory write 1 (in use) | 50 |

This assumes that the movie runs at full rate on a real DS. Nobody has compared
it with one. If a game drops pictures or its music drifts, look here first.

## Interrupt waits

Both CPUs used to be woken at each vertical blank, whatever they waited for.
That is gone. IntrWait and VBlankIntrWait now look at the flags that the
program's handler sets, at DTCM + 0x3ff8 on the ARM9 and 0x0380fff8 on the ARM7.

## Checked on 2026-12-30

Ten games ran for 900 frames from power on and showed the scenes they showed
before. Mario Kart DS, Pokémon HeartGold and Kirby gave the same state again
from a saved one. HeartGold and Platinum read the right date and time from the
clock. Nothing was played by hand.
