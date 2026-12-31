# 3D on the graphics chip

"Acceleration" (F4, `--accelerate 2` or `4` without a window) draws 3D 2 or 4
times finer each way with OpenGL. `accel.rs` is what the rest of ezds sees,
`hard.rs` the drawing, and `glcontext.rs`, from ezps, a context without a
window.

## What it may not change

What a program can read back always comes from `raster.rs`. A frame with a
display capture is drawn by both. In other frames the console's own picture is
made from the finer one, to save the software's work. So a save state can differ
in one place only, the picture it stores. Checked in New Super Mario Bros.,
Mario Kart DS, Super Mario 64 DS and Phantom Hourglass.

## How it works

- Corners have a second position in sixteenths of a pixel (`Corner::fine`). It
  is not in save states: the first frame after loading one has the coarse
  positions.
- Shaders read textures and palettes straight from a copy of video memory, so
  nothing is decoded or cached. Only the rows that changed are sent.
- The chip skips what is hidden only if it works out the depth itself. Many games
  sort by w, and w is not straight across a surface, so the shader had to set
  it. 1 - near / w has the same order and is straight. `near` in `hard.rs` picks
  it when the furthest w is less than 1024 times the nearest: Super Mario 64 DS
  has 52 times, Mario Kart DS 866. Beyond that, and for "equal depth", the
  shader sets the depth.
- The chip copies its picture to a buffer while the drawing thread goes on.
  `Scene::settle_3d` waits for it when the first lines are drawn.
- The stencil has the polygon number, a bit for translucent surfaces and one for
  shadows.
- `ppu.rs` mixes the finer 3D with the 2D layers, dot by dot where it has to.
- Games with 3D on both screens draw them in turns and show a capture of the one
  that waits. Mario Kart DS and Phantom Hourglass do. `Kept` has the finer dots
  of a capture by their place in video memory, so both screens stay fine. They
  are dropped when the program writes something else there.

## When a driver draws wrong

Some drivers report no error and draw something else. On the Android emulator
the 3D was gone: its driver numbers a shader's outputs in the order they are
first set, not as `layout(location)` says. So the shaders set them in that
order. And `Fine::draws_right` draws a small scene with the chip and with the
software when acceleration starts. If more than 5 in 100 pixels differ, ezds
says "the graphics chip draws wrong" and stays with the software.

## How it differs from the software

- Several translucent surfaces over an empty pixel are mixed by weight. The
  console takes the first one whole. There is no stencil bit left for this.
- The console drops the rest of a whole colour each time it blends. The shaders
  count how often, and take half of one off for each. Without that the title of
  Super Mario 64 DS had a background one step too bright. A colour can still be
  off by one step.
- Outlines are found before translucent polygons are drawn.
- "Equal depth" also takes what is nearer.
- A capture that is narrow or mixed with an older picture, and a 3D layer with a
  mosaic, stay coarse.

A test in `hard.rs` draws made-up scenes both ways: every texture format,
blending, toon, highlight, shadows, outlines, fog and the rear picture. Under
one in a thousand pixels differed, on Mesa, on an Intel UHD 630 and on the
Android emulator. A second test blends faint colours over black. Both pass
without testing anything where there is no OpenGL, and print "skipped" then
(`-- --nocapture`).

## Speed

Milliseconds a frame on media-server (i7-9700, Intel UHD 630):

| Scene | Off | 2x | 4x |
| --- | --- | --- | --- |
| New Super Mario Bros. | 3.9-4.2 | 6.0 | 9.6 |
| Mario Kart DS | 6.8 | 6.0-8.0 | 16.5-19.8 |
| Super Mario 64 DS title | 6.4 | 6.5 | 12.6 |

A frame lasts 16.7. Mario Kart DS at 4x spends about 6 ms on the chip, 3.5 on
copying the picture back and 5.6 on mixing it with 2D. All three are on the
drawing thread, one after the other. Mixing on several threads is the next thing
to try.

Mario 64 has compressed textures over almost three screens of solid polygons,
so at 4x the chip needed 10 ms for them. Later, on the same computer, the mean
of 400 frames as fast as they go, three runs:

| Scene at 4x | Before | Chip works out the depth, copies by itself |
| --- | --- | --- |
| Super Mario 64 DS title | 16.9-17.0 | 12.6 |
| Mario Kart DS | 12.1 | 10.3-10.4 |
| New Super Mario Bros. | 6.7 | 6.2-6.3 |

The copy is 0.4 ms of that. Reading textures two bytes at a time gave 0.25 ms
in Mario 64. At 2x the copy alone changed nothing that could be measured. At most
11 of 1.5 million dots differ from before.

The software path became faster in passing: `Mixer::nearest` finds the two
nearest layers for a whole line at once. Advance Wars went from 5.4 to 4.8 ms
and FFTA2 from 4.3 to 3.8 on the desktop used for the [speed notes](speed.md).

## Testing

`cargo ndk -t x86_64 test --lib --no-run --features android` builds the test for
the Android emulator. Push it to `/data/local/tmp` and run it from `adb shell`.

An SSH session on Windows gets no graphics driver, only OpenGL 1.1. Run the test
as a scheduled task of the user who is logged in. On Linux without EGL, unpack
the packages `libegl1`, `libegl-mesa0`, `libglvnd0` and `libgbm1` anywhere, and
set `LD_LIBRARY_PATH` and `__EGL_VENDOR_LIBRARY_DIRS` to them: Mesa then draws
on the processor.
