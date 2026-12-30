# Sound

`sound.rs` makes one stereo sample every 1024 bus clocks. The channels catch up
when the ARM7 touches a sound register and after each part of a line.

- **Reading ahead matters.** Games record the mixer into a loop that another
  channel is playing, for echo and surround. The channel must read each part
  before the capture unit writes over it. Without the four words it reads
  ahead, the recording came back two samples later instead of one loop later.
- **Channels now end.** Before, a channel that was started stayed busy for
  ever. EZDS09 stores the channel positions. Older states have none: loops and
  tones start again from the top, and other sounds count as finished.
- **The rate is the console's own.** `Stream` in `ui/audio.rs` goes from there
  to the sound card in one step.

## Checked on 2026-12-30

Five games ran for 1200 frames from power on without input: New Super Mario
Bros., Super Mario 64 DS, Mario Kart DS, Advance Wars and Final Fantasy
Tactics A2. All made sound, and frame 1200 was the same picture as before.
At most 5 samples in 1000 were clipped in any second. Mario Kart DS and Final
Fantasy Tactics A2 gave the same sound and state again from a saved state.

## First report from a phone

The owner played Mario Kart DS on a phone at full speed: "only the sound is a bit
off sometimes". What was looked at on 2026-12-30:

- **The emulated sound is not the cause found.** Mario Kart DS and New Super Mario
  Bros. record all of the mixer and play it back through channels 1 and 3, after
  the program has widened the stereo. Over 30 seconds of each, left plus right came
  back whole for every sample, exactly one loop later. The speed work of that day did
  not change a sample.
- **The playback was not even.** The app ran at most two frames for a picture and
  forgot the rest. In a simulation of a 60 Hz phone, a game held up for 50 ms lost a
  frame or two, and the pitch fell by up to 190 cents. Now missed frames are made up
  for over the next pictures (`CATCH_UP` in `android/src/app.rs`): 63 cents at worst.
- **After running dry, the sound could start again up to 10 semitones too high**,
  because it took the catching up for the game's speed. That is fixed in `Stream`.

A hold-up of 83 ms is still heard as a gap. Whether this is what the owner heard is
not known. If not, ask whether it crackles, bends, or plays wrong notes.
