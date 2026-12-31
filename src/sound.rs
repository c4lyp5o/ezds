//! The ARM7's sixteen sound channels, the mixer and the two capture units.
//!
//! The mixer makes one stereo sample every 1024 bus clocks. The channels run
//! up to the current tick when a register is touched and after each part of a
//! line, so a note starts where the program put it.
use crate::{
    machine::{Bus, Memory},
    state::{Reader, Writer},
};

/// Bus clocks from one stereo sample to the next.
const PERIOD: u64 = 1024;
/// Stereo samples per second.
pub const RATE: f64 = 33_513_982.0 / PERIOD as f64;
/// Channel timers count at half the bus clock.
const COUNTS: u32 = PERIOD as u32 / 2;

const LOUD: i16 = 0x7fff;
const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// The IMA-ADPCM decoder: the last value and the place in [`STEPS`].
#[derive(Clone, Copy, Default)]
struct Adpcm {
    value: i16,
    index: u8,
}

impl Adpcm {
    fn decode(&mut self, code: u8) {
        let step = STEPS[usize::from(self.index)];
        let mut change = step / 8;
        for (bit, part) in [(1, step / 4), (2, step / 2), (4, step)] {
            if code & bit != 0 {
                change += part;
            }
        }
        if code & 8 != 0 {
            change = -change;
        }
        self.value = (i32::from(self.value) + change).clamp(-0x7fff, 0x7fff) as i16;
        let move_by = [-1, -1, -1, -1, 2, 4, 6, 8][usize::from(code & 7)];
        self.index = (self.index as i8 + move_by).clamp(0, 88) as u8;
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    /// Samples from the start of the data. Below zero, it is yet to begin.
    at: i32,
    timer: u16,
    sample: i16,
    adpcm: Adpcm,
    /// The decoder as it was at the start of the loop.
    again: Adpcm,
    noise: u16,
    /// The word being played, and the ones read ahead of it. A capture unit
    /// writes to the loop that a channel plays; by then the channel has read
    /// that part, and plays the new sound the next time round.
    word: u32,
    ahead: [u32; 4],
    /// The next word to read.
    fetch: u32,
}

#[derive(Clone, Copy, Default)]
struct Capture {
    /// Bytes written so far.
    at: u32,
    timer: u16,
}

#[derive(Default)]
pub struct Sound {
    channels: [Channel; 16],
    captures: [Capture; 2],
    /// The tick of the next stereo sample. Always a multiple of [`PERIOD`].
    next: u64,
    /// Whether to keep what is played, and what has been kept.
    pub wanted: bool,
    pub samples: Vec<i16>,
}

/// Move a timer on by one stereo sample. Returns how often it ran over.
fn overflows(timer: &mut u16, reload: u16) -> u32 {
    let mut count = u32::from(*timer) + COUNTS;
    let mut times = 0;
    while count > 0xffff {
        count = count - 0x10000 + u32::from(reload);
        times += 1;
    }
    *timer = count as u16;
    times
}

/// A volume or pan setting: 127 counts as 128.
fn level(v: u8) -> i32 {
    let v = i32::from(v & 127);
    if v == 127 { 128 } else { v }
}

fn clip(v: i32) -> i16 {
    v.clamp(-0x8000, 0x7fff) as i16
}

/// Sound data comes from main or work RAM. The registers are out of reach.
fn reachable(a: u32) -> bool {
    matches!(a >> 24, 2 | 3)
}

impl Memory {
    fn sound16(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.io[1][at], self.io[1][at + 1]])
    }

    fn sound32(&self, at: usize) -> u32 {
        u32::from(self.sound16(at)) | u32::from(self.sound16(at + 2)) << 16
    }

    /// Play up to the current tick.
    #[inline]
    pub fn run_sound(&mut self) {
        if self.sound.next <= self.tick {
            // Apart, so that the channels can read memory.
            let mut sound = std::mem::take(&mut self.sound);
            while sound.next <= self.tick {
                sound.step(self);
                sound.next += PERIOD;
            }
            self.sound = sound;
        }
    }

    /// The ARM7 writes a byte to a sound register.
    pub fn write_sound(&mut self, at: usize, v: u8) {
        self.run_sound();
        let old = std::mem::replace(&mut self.io[1][at], v);
        if v & !old & 128 == 0 {
            return;
        }
        match at {
            0x400..0x500 if at & 15 == 3 => self.start_channel(at >> 4 & 15),
            0x508 | 0x509 => self.start_capture(at & 1),
            _ => (),
        }
    }

    fn start_channel(&mut self, n: usize) {
        let base = 0x400 + n * 16;
        let tone = self.io[1][base + 3] >> 5 & 3 == 3;
        let mut channel = Channel {
            at: if tone { -1 } else { -3 },
            timer: self.sound16(base + 8),
            noise: 0x7fff,
            ..Channel::default()
        };
        if !tone {
            (0..channel.ahead.len()).for_each(|_| channel.next_word(n, self));
        }
        self.sound.channels[n] = channel;
    }

    fn start_capture(&mut self, n: usize) {
        self.sound.captures[n] = Capture {
            at: 0,
            timer: self.sound16(0x418 + n * 32),
        };
    }

    /// After loading a state: play on from its tick. States from before there
    /// was sound have no channel positions. Loops and tones start again; the
    /// rest count as played.
    pub fn resume_sound(&mut self, positions: bool) {
        self.sound.next = (self.tick | (PERIOD - 1)) + 1;
        if positions {
            return;
        }
        for n in 0..16 {
            let control = self.io[1][0x403 + n * 16];
            if control & 128 == 0 {
                continue;
            }
            if control >> 5 & 3 == 3 || control >> 3 & 3 == 1 {
                self.start_channel(n);
            } else {
                self.io[1][0x403 + n * 16] &= 127;
            }
        }
        for n in 0..2 {
            self.start_capture(n);
        }
    }
}

impl Channel {
    /// Take the next word of data, and read one more ahead.
    fn next_word(&mut self, n: usize, m: &mut Memory) {
        let base = 0x400 + n * 16;
        let from = (m.sound32(base + 4) & 0x07ff_fffc).wrapping_add(self.fetch.wrapping_mul(4));
        self.word = self.ahead[0];
        self.ahead.rotate_left(1);
        self.ahead[3] = if reachable(from) {
            Bus(m, 1).load32(from)
        } else {
            0
        };
        self.fetch = self.fetch.wrapping_add(1);
        let start = u32::from(m.sound16(base + 10));
        let end = start + (m.sound32(base + 12) & 0x3f_ffff);
        if self.fetch >= end && m.io[1][base + 3] & 8 != 0 {
            self.fetch = start;
        }
    }

    /// Move on by one sample. Returns false at the end of the sound.
    fn advance(&mut self, n: usize, m: &mut Memory) -> bool {
        let base = 0x400 + n * 16;
        let control = m.io[1][base + 3];
        self.at = self.at.wrapping_add(1);
        let format = control >> 5 & 3;
        if format == 3 {
            self.tone(n, control & 7);
            return true;
        }
        if self.at < 0 {
            return true;
        }
        // Samples in a word of data. The header of ADPCM counts as eight.
        let per_word = [4, 2, 8][usize::from(format)];
        let start = i32::from(m.sound16(base + 10)) * per_word;
        let length = (m.sound32(base + 12) & 0x3f_ffff) as i32 * per_word;
        if format == 2 && self.at < 8 {
            if self.at == 0 {
                self.next_word(n, m);
                self.adpcm = Adpcm {
                    value: self.word as i16,
                    index: (self.word >> 16 & 127).min(88) as u8,
                };
            }
            return true;
        }
        if self.at >= start + length {
            match control >> 3 & 3 {
                1 | 3 => {
                    self.at = start;
                    self.adpcm = self.again;
                }
                2 => return false,
                _ => (),
            }
        }
        let part = (self.at % per_word) as u32;
        if part == 0 {
            self.next_word(n, m);
        }
        let word = self.word;
        self.sample = match format {
            0 => ((word >> (part * 8)) as i8 as i16) << 8,
            1 => (word >> (part * 16)) as i16,
            _ => {
                if self.at == start {
                    self.again = self.adpcm;
                }
                self.adpcm.decode((word >> (part * 4)) as u8 & 15);
                self.adpcm.value
            }
        };
        true
    }

    /// Channels 8 to 13 play square waves, 14 and 15 noise.
    fn tone(&mut self, n: usize, duty: u8) {
        let high = match n {
            8..=13 => duty != 7 && self.at & 7 >= 7 - i32::from(duty),
            14.. => {
                let carry = self.noise & 1 != 0;
                self.noise >>= 1;
                if carry {
                    self.noise ^= 0x6000;
                }
                !carry
            }
            _ => return,
        };
        self.sample = if high { LOUD } else { -LOUD };
    }
}

impl Sound {
    /// A frame without sound, for a console that sleeps.
    pub fn silence(&mut self) {
        if self.wanted {
            let more = (263 * 2130 / PERIOD) as usize * 2;
            self.samples.resize(self.samples.len() + more, 0);
        }
    }

    /// Make one stereo sample.
    fn step(&mut self, m: &mut Memory) {
        let control = m.sound16(0x500);
        let out = if control & 0x8000 == 0 {
            [0; 2]
        } else {
            self.mix(m, control)
        };
        if self.wanted {
            self.samples.extend(out);
        }
    }

    fn mix(&mut self, m: &mut Memory, control: u16) -> [i16; 2] {
        // Levels keep four bits below the sample.
        let mut mixer = [0; 2];
        let mut apart = [[0; 2]; 2];
        let mut before_pan = [0; 2];
        for (n, channel) in self.channels.iter_mut().enumerate() {
            let base = 0x400 + n * 16;
            if m.io[1][base + 3] & 128 != 0 {
                let reload = m.sound16(base + 8);
                for _ in 0..overflows(&mut channel.timer, reload) {
                    if !channel.advance(n, m) {
                        m.io[1][base + 3] &= 127;
                        break;
                    }
                }
            }
            let io = &m.io[1][base..base + 4];
            // A sound that has ended can hold its last sample.
            if channel.sample == 0 || (io[3] | io[1]) & 128 == 0 {
                continue;
            }
            let shift = [0, 1, 2, 4][usize::from(io[1] & 3)];
            let loud = (i32::from(channel.sample) * level(io[0])) >> shift;
            let pan = level(io[2]);
            let sides = [128 - pan, pan].map(|side| (loud * side) >> 10);
            if matches!(n, 0 | 2) {
                before_pan[n / 2] = loud >> 7;
            }
            // Channels 1 and 3 can go past the mixer.
            if matches!(n, 1 | 3) {
                apart[n / 2] = sides;
            }
            if !(n == 1 && control & 0x1000 != 0 || n == 3 && control & 0x2000 != 0) {
                mixer[0] += sides[0];
                mixer[1] += sides[1];
            }
        }
        for n in 0..2 {
            self.captures[n].step(n, [mixer[n] >> 4, before_pan[n]], m);
        }
        let master = level(control as u8);
        std::array::from_fn(|side| {
            let from = match control >> (8 + side * 2) & 3 {
                0 => mixer[side],
                1 => apart[0][side],
                2 => apart[1][side],
                _ => apart[0][side] + apart[1][side],
            };
            // The mixer's level at full volume is that of the speaker.
            clip((from * master) >> 11)
        })
    }

    pub fn save(&self, w: &mut Writer) {
        for c in &self.channels {
            w.u32(c.at as u32);
            w.u16(c.timer);
            w.u16(c.sample as u16);
            for a in [c.adpcm, c.again] {
                w.u16(a.value as u16);
                w.u8(a.index);
            }
            w.u16(c.noise);
            w.u32(c.word);
            w.u32s(&c.ahead);
            w.u32(c.fetch);
        }
        for c in &self.captures {
            w.u32(c.at);
            w.u16(c.timer);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        for c in &mut self.channels {
            c.at = r.u32()? as i32;
            c.timer = r.u16()?;
            c.sample = r.u16()? as i16;
            for a in [&mut c.adpcm, &mut c.again] {
                a.value = r.u16()? as i16;
                a.index = r.u8()?.min(88);
            }
            c.noise = r.u16()?;
            c.word = r.u32()?;
            for word in &mut c.ahead {
                *word = r.u32()?;
            }
            c.fetch = r.u32()?;
        }
        for c in &mut self.captures {
            c.at = r.u32()?;
            c.timer = r.u16()?;
        }
        Ok(())
    }
}

impl Capture {
    /// Record a side of the mixer or a channel, at the pace of channel 1 or 3.
    /// Adding that channel to channel 0 or 2 (bit 0) is not done.
    fn step(&mut self, n: usize, sources: [i32; 2], m: &mut Memory) {
        let control = m.io[1][0x508 + n];
        if control & 128 == 0 {
            return;
        }
        let dest = m.sound32(0x510 + n * 8) & 0x07ff_fffc;
        let length = u32::from(m.sound16(0x514 + n * 8)).max(1) * 4;
        let v = clip(sources[usize::from(control >> 1 & 1)]);
        let reload = m.sound16(0x418 + n * 32);
        for _ in 0..overflows(&mut self.timer, reload) {
            let to = dest.wrapping_add(self.at);
            let mut bus = Bus(m, 1);
            let bytes = if control & 8 != 0 { 1 } else { 2 };
            if reachable(to) {
                match bytes {
                    1 => bus.store8(to, (v >> 8) as u8),
                    _ => bus.store16(to, v as u16),
                }
            }
            self.at += bytes;
            if self.at >= length {
                self.at = 0;
                if control & 4 != 0 {
                    m.io[1][0x508 + n] &= 127;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arm7::ArmBus;

    const DATA: u32 = 0x0200_0000;
    /// One new sample for each stereo sample.
    const EACH: u32 = 0x10000 - COUNTS;

    /// Sound on at full volume, with `data` in main memory.
    fn setup(data: &[u8]) -> Memory {
        let mut m = Memory::default();
        m.ram[..data.len()].copy_from_slice(data);
        m.sound.wanted = true;
        Bus(&mut m, 1).write16(0x0400_0500, 0x807f);
        m
    }

    /// Start a channel at full volume on the left.
    fn start(m: &mut Memory, n: u32, mode: u32, from: u32, words: u32) {
        let base = 0x0400_0400 + n * 16;
        let mut bus = Bus(m, 1);
        bus.write32(base + 4, DATA);
        bus.write32(base + 8, EACH | from << 16);
        bus.write32(base + 12, words);
        bus.write32(base, 0x8000_007f | mode);
    }

    /// The left side of the next `n` samples.
    fn left(m: &mut Memory, n: u64) -> Vec<i16> {
        m.sound.samples.clear();
        m.tick += n * PERIOD;
        m.run_sound();
        m.sound
            .samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| s[0])
            .collect()
    }

    #[test]
    fn a_loop_repeats_and_a_single_sound_ends() {
        let mut m = setup(&[1, 2, 3, 4, 5, 6, 7, 8]);
        start(&mut m, 0, 1 << 27, 1, 1);
        let heard = left(&mut m, 16).iter().map(|v| v >> 8).collect::<Vec<_>>();
        assert_eq!(heard, [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8, 5, 6]);
        let mut m = setup(&[0, 1, 0, 2]);
        start(&mut m, 4, 1 << 29 | 2 << 27, 0, 1);
        assert_eq!(left(&mut m, 6), [0, 0, 256, 512, 0, 0]);
        assert_eq!(Bus(&mut m, 1).read8(0x0400_0443) & 128, 0);
        // The same, holding the last sample.
        start(&mut m, 4, 1 << 29 | 2 << 27 | 1 << 15, 0, 1);
        assert_eq!(left(&mut m, 6), [0, 0, 256, 512, 512, 512]);
    }

    #[test]
    fn adpcm_decodes_and_restores_its_loop() {
        // A header of 1000 and step 0, then two words. The loop is the second.
        let mut m = setup(&[0xe8, 3, 0, 0, 0x77, 0, 0, 0, 0x17, 0x80, 0, 0]);
        start(&mut m, 0, 2 << 29 | 1 << 27, 2, 1);
        let heard = left(&mut m, 34);
        // 7 adds 7 / 8 + 7 / 4 + 7 / 2 + 7 to 1000, then 30 to 1011.
        assert_eq!(heard[10..12], [1011, 1041]);
        assert_eq!(heard[18..26], heard[26..34]);
        assert_ne!(heard[18], heard[17]);
        let mut a = Adpcm::default();
        (0..200).for_each(|_| a.decode(7));
        assert_eq!((a.value, a.index), (0x7fff, 88));
        (0..200).for_each(|_| a.decode(15));
        assert_eq!(a.value, -0x7fff);
    }

    #[test]
    fn tones_and_noise_need_no_data() {
        let mut m = setup(&[]);
        start(&mut m, 8, 3 << 29 | 1 << 24, 0, 0);
        let heard = left(&mut m, 17);
        let high = heard.iter().map(|&v| u8::from(v > 0)).collect::<Vec<_>>();
        assert_eq!(high, [0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1, 0]);
        let mut m = setup(&[]);
        start(&mut m, 14, 3 << 29, 0, 0);
        // The register starts as fifteen ones.
        let heard = left(&mut m, 17);
        assert!(heard[..13].iter().all(|&v| v < 0));
        assert!(heard[13..].iter().any(|&v| v > 0));
        // Channels without a tone generator stay silent.
        let mut m = setup(&[]);
        start(&mut m, 3, 3 << 29, 0, 0);
        assert_eq!(left(&mut m, 8), [0; 8]);
    }

    #[test]
    fn volume_pan_and_master() {
        let data = 0x4000u16.to_le_bytes().repeat(2);
        let mut m = setup(&data);
        start(&mut m, 0, 1 << 29 | 1 << 27 | 64 << 16, 0, 1);
        left(&mut m, 8);
        assert_eq!(m.sound.samples[14..], [0x2000, 0x2000]);
        // Half volume, divided by 16, at half the master volume.
        let mut bus = Bus(&mut m, 1);
        bus.write16(0x0400_0400, 0x340);
        bus.write8(0x0400_0500, 64);
        left(&mut m, 1);
        assert_eq!(m.sound.samples, [0x80, 0x80]);
        Bus(&mut m, 1).write8(0x0400_0501, 0);
        assert_eq!(left(&mut m, 2), [0, 0], "switched off");
        // All sixteen at once are clipped.
        let mut m = setup(&0x7fffu16.to_le_bytes().repeat(2));
        (0..16).for_each(|n| start(&mut m, n, 1 << 29 | 1 << 27, 0, 1));
        assert_eq!(left(&mut m, 8)[7], 0x7fff);
    }

    #[test]
    fn capture_records_the_mixer_without_the_channel_that_plays_it() {
        let mut m = setup(&0x1234u16.to_le_bytes().repeat(2));
        // Channel 1 goes past the mixer and is all that is heard on the left.
        Bus(&mut m, 1).write16(0x0400_0500, 0x917f);
        start(&mut m, 0, 1 << 29 | 1 << 27, 0, 1);
        let mut bus = Bus(&mut m, 1);
        bus.write32(0x0400_0414, DATA + 0x100);
        bus.write32(0x0400_0418, EACH);
        bus.write32(0x0400_041c, 16);
        bus.write32(0x0400_0410, 0xa800_007f);
        bus.write32(0x0400_0510, DATA + 0x100);
        bus.write16(0x0400_0514, 16);
        bus.write8(0x0400_0508, 0x80);
        let heard = left(&mut m, 40);
        assert_eq!(m.ram[0x104..0x140], 0x1234u16.to_le_bytes().repeat(30));
        assert_eq!(m.ram[0x140..0x142], [0; 2]);
        // It comes round one loop later.
        assert!(heard[..36].iter().all(|&v| v == 0));
        assert_eq!(heard[36..], [0x1234; 4]);
        // Once only.
        Bus(&mut m, 1).write8(0x0400_0508, 0);
        Bus(&mut m, 1).write8(0x0400_0508, 0x84);
        left(&mut m, 32);
        assert_eq!(Bus(&mut m, 1).read8(0x0400_0508), 4);
    }

    #[test]
    fn older_states_keep_only_what_loops() {
        let mut m = setup(&[9; 4]);
        start(&mut m, 0, 1 << 27, 0, 1);
        start(&mut m, 1, 2 << 27, 0, 1);
        m.sound.channels = Default::default();
        m.resume_sound(false);
        assert_eq!((m.io[1][0x403] & 128, m.io[1][0x413] & 128), (128, 0));
        assert_eq!(m.sound.channels[0].at, -3);
    }
}
