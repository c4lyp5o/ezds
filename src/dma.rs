//! DMA channels latch addresses on enable and run on their selected event.
use crate::machine::{Bus, Memory, Nine};

#[derive(Clone, Copy, Default)]
pub struct Channel {
    pub source: u32,
    pub dest: u32,
}

impl Memory {
    /// Run the channels waiting for `event`. A card transfer asks again for
    /// each word, until it ends or no channel takes one.
    pub fn dma(&mut self, cpu: usize, event: u32) {
        let card = event == [5, 2][cpu];
        while self.dma_once(cpu, event) && card && self.card[cpu].ready() {}
    }

    /// A channel was switched on, or the card has data.
    pub fn dma_card(&mut self, cpu: usize) {
        if self.card[cpu].ready() {
            self.dma(cpu, [5, 2][cpu]);
        }
    }

    /// Engine A shows or captures a picture that comes from main memory.
    pub fn wants_line(&self) -> bool {
        let io = &self.io[0];
        io[2] & 3 == 3 || self.capturing && io[0x67] & 2 != 0
    }

    /// Have a line of it sent, a few pixels at a time. What does not come is
    /// black.
    pub fn receive_line(&mut self) -> [u16; 256] {
        self.sent.clear();
        while self.sent.len() < 256 && self.dma_once(0, 4) {}
        std::array::from_fn(|x| self.sent.get(x).copied().unwrap_or(0))
    }

    /// Switch off the ARM9's channels that wait for `event`.
    pub fn stop_dma(&mut self, event: u8) {
        for channel in 0..4 {
            let control = &mut self.io[0][0xbb + channel * 12];
            if *control >> 3 & 7 == event {
                *control &= 127;
            }
        }
    }

    fn dma_once(&mut self, cpu: usize, event: u32) -> bool {
        let mut ran = false;
        for channel in 0..4 {
            let at = 0xb0 + channel * 12;
            let read = |i| u32::from_le_bytes(self.io[cpu][i..i + 4].try_into().unwrap());
            let control = read(at + 8);
            let timing = if cpu == 0 {
                control >> 27 & 7
            } else {
                control >> 28 & 3
            };
            // The geometry engine always has room, so its DMA starts at once.
            let timing = if cpu == 0 && timing == 7 { 0 } else { timing };
            if control >> 31 == 0 || timing != event {
                continue;
            }
            let mask = if cpu == 0 { 0x1f_ffff } else { 0xffff };
            let count = match control & mask {
                0 => mask + 1,
                count => count,
            };
            let width = if control & (1 << 26) != 0 { 4 } else { 2 };
            let mut cursor = self.dma_channels[cpu][channel];
            let dest_mode = control >> 21 & 3;
            let source_mode = control >> 23 & 3;
            let repeat = event != 0 && control & (1 << 25) != 0;
            // Stop before touching the bus so DMA cannot recursively start itself.
            self.io[cpu][at + 11] &= 127;
            self.dma_running = true;
            ran = true;
            let mut bus = Bus(self, cpu);
            let mut left = count;
            // Display lists: most of what some games move.
            if width == 4 && dest_mode == 2 && bus.is_geometry_fifo(cursor.dest) {
                let mut bus = Bus(&mut *bus.0, Nine);
                for _ in 0..std::mem::take(&mut left) {
                    bus.charge_dma(cursor.source, true);
                    bus.charge_dma(cursor.dest, true);
                    let word = bus.load32(cursor.source);
                    bus.send_geometry(cursor.dest, word);
                    cursor.source = advance(cursor.source, 4, source_mode);
                }
            }
            for _ in 0..left {
                bus.charge_dma(cursor.source, width == 4);
                bus.charge_dma(cursor.dest, width == 4);
                if width == 4 {
                    let word = bus.load32(cursor.source & !3);
                    bus.store32(cursor.dest & !3, word);
                } else {
                    let half = bus.load16(cursor.source & !1);
                    bus.store16(cursor.dest & !1, half);
                }
                cursor.source = advance(cursor.source, width, source_mode);
                cursor.dest = advance(cursor.dest, width, dest_mode);
            }
            self.dma_running = false;
            if repeat {
                self.io[cpu][at + 11] |= 128;
                if dest_mode == 3 {
                    cursor.dest =
                        u32::from_le_bytes(self.io[cpu][at + 4..at + 8].try_into().unwrap());
                }
            }
            self.dma_channels[cpu][channel] = cursor;
            if control & (1 << 30) != 0 {
                self.io[cpu][0x215] |= 1 << channel;
            }
        }
        ran
    }
}

fn advance(address: u32, width: u32, mode: u32) -> u32 {
    match mode {
        1 => address.wrapping_sub(width),
        2 => address,
        _ => address.wrapping_add(width),
    }
}

#[cfg(test)]
use crate::arm7::ArmBus;
#[test]
fn immediate_dma_copies_and_raises_interrupt() {
    let mut memory = Memory::default();
    let mut bus = Bus(&mut memory, 0);
    bus.write32(0x02000000, 0x12345678);
    bus.write32(0x040000b0, 0x02000000);
    bus.write32(0x040000b4, 0x02000100);
    bus.write32(0x040000b8, 0xc4000001);
    assert_eq!(bus.read32(0x02000100), 0x12345678);
    assert_eq!(bus.read32(0x040000b8) >> 31, 0);
    assert_eq!(bus.read32(0x04000214), 1 << 8);
}

#[test]
fn a_picture_comes_straight_from_main_memory() {
    let mut memory = Memory::default();
    let mut bus = Bus(&mut memory, 0);
    for x in 0..512 {
        bus.store16(0x02000000 + x * 2, x as u16);
    }
    bus.write32(0x04000000, 3 << 16);
    bus.write32(0x040000b0, 0x02000000);
    bus.write32(0x040000b4, 0x04000068);
    // Four words at a time, again and again.
    bus.write32(0x040000b8, 0xe640_0004);
    assert!(memory.wants_line());
    assert_eq!(memory.receive_line(), std::array::from_fn(|x| x as u16));
    assert_eq!(memory.receive_line()[..2], [256, 257], "the next line");
    memory.stop_dma(4);
    assert_eq!(memory.receive_line(), [0; 256]);
}

#[test]
fn card_dma_takes_a_word_for_each_request() {
    let mut memory = Memory {
        rom: std::sync::Arc::new((0..=255).cycle().take(0x9000).collect()),
        ..Memory::default()
    };
    let mut bus = Bus(&mut memory, 0);
    bus.write32(0x040000d4, 0x04100010);
    bus.write32(0x040000d8, 0x02000000);
    bus.write32(0x040000dc, 0xaf000001);
    bus.write16(0x040001a0, 0x8000);
    bus.write32(0x040001a8, 0x810000b7);
    bus.write32(0x040001ac, 0);
    bus.write32(0x040001a4, 0x81000000);
    assert_eq!(bus.read32(0x040001a4) >> 31, 0);
    assert_eq!(bus.read32(0x020001fc), 0xfffefdfc);
}

#[test]
fn a_display_list_by_dma_is_the_same_as_by_hand() {
    // Set the mode, then load a matrix, then scale it, packed in one word.
    let list: Vec<u32> = [0x001b_1610].into_iter().chain(1..=20).collect();
    let [by_dma, by_hand] = [true, false].map(|dma| {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 0);
        for (i, &word) in list.iter().enumerate() {
            bus.store32(0x02000000 + i as u32 * 4, word);
        }
        if dma {
            bus.store32(0x040000b0, 0x02000000);
            bus.store32(0x040000b4, 0x04000400);
            bus.store32(0x040000b8, 0xbc40_0000 | list.len() as u32);
        } else {
            list.iter().for_each(|&word| bus.store32(0x04000400, word));
        }
        // Past the end of the work, or the times would differ.
        memory.gx.set_time(1 << 20);
        let clip: Vec<u32> = (0..16).map(|i| memory.gx.read(0x640 + i * 4)).collect();
        (clip, memory.gx.read(0x600))
    });
    assert_eq!(by_dma, by_hand);
    assert_ne!(by_dma.0[0], 1 << 12, "the list ran");
}
