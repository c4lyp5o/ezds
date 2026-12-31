//! Shared memory and one view of it per processor. Index zero is ARM9.
use crate::{arm7::ArmBus, console::Button};

/// What HALTCNT holds from when the console goes to sleep until it wakes.
const SLEEP: u8 = 0xc0;

/// Memory of a fixed size, so that a masked offset needs no check.
type Block<const N: usize> = Box<[u8; N]>;
fn block<const N: usize>() -> Block<N> {
    vec![0; N].try_into().unwrap()
}

/// The `N` bytes at an offset, which is a multiple of `N` in a block whose size is
/// a power of two times `N`.
#[inline(always)]
fn unit<const N: usize>(block: &mut [u8], i: usize) -> &mut [u8; N] {
    (&mut block[i..i + N]).try_into().unwrap()
}

pub struct Memory {
    pub rom: std::sync::Arc<Vec<u8>>,
    pub card: [crate::card::Transfer; 2],
    pub spi: crate::spi::Spi,
    pub backup: crate::backup::Backup,
    /// The infrared port is passing this transfer on to the save chip.
    pub infrared_passed: bool,
    pub dma_channels: [[crate::dma::Channel; 4]; 2],
    pub dma_running: bool,
    pub timers: [[u16; 4]; 2],
    pub tick: u64,
    /// How often each CPU has changed anything, and anything the other CPU
    /// can see. Used to notice loops that only wait.
    pub changes: [u32; 2],
    pub shared_changes: [u32; 2],
    /// The CPU has read something that moves by itself or by being read.
    pub volatile: [bool; 2],
    /// Worked out from the registers by [`Self::refresh`].
    pub fast_timers: bool,
    pub maps: [crate::vram::Map; 12],
    pub gx: crate::gx::Gx,
    /// What changed that pictures are made from: a bit for each page of video
    /// memory, and those in `drawing.rs`.
    pub redraw: u64,
    pub sound: crate::sound::Sound,
    pub rtc: crate::rtc::Rtc,
    /// CPU clocks from the current tick until each CPU can go on.
    pub busy: [u32; 2],
    /// The CPU is inside a BIOS call that waits for an interrupt.
    pub waiting: [bool; 2],
    pub capturing: bool,
    /// Pixels that the program sent for the line at hand.
    pub sent: Vec<u16>,
    /// Affine backgrounds count their position down the screen.
    pub affine: [[[i32; 2]; 2]; 2],
    pub touch: Option<(u8, u8)>,
    /// The player blows into the microphone.
    pub blowing: bool,
    /// The program has listened to the microphone.
    pub listened: bool,
    pub tcm: Block<49152>,
    pub queues: [std::collections::VecDeque<u32>; 2],
    pub ram: Block<0x400000>,
    pub shared: Block<32768>,
    pub local: Block<65536>,
    pub io: [Block<8192>; 2],
    pub palette: Vec<u8>,
    pub vram: Vec<u8>,
    pub oam: Vec<u8>,
    pub cp: [u32; 16],
    /// Where the memory inside the ARM9 is, from `cp`: the instruction memory
    /// ends here, and the data memory has this start and size. Not there: 0.
    pub itcm_end: u32,
    pub dtcm: [u32; 2],
    pub halted: [bool; 2],
    pub delay_until: [u64; 2],
    /// The BIOS call being made is only part done.
    pub again: bool,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            touch: None,
            blowing: false,
            listened: false,
            rom: Default::default(),
            card: Default::default(),
            spi: Default::default(),
            backup: Default::default(),
            infrared_passed: false,
            dma_channels: Default::default(),
            dma_running: false,
            timers: [[0; 4]; 2],
            tick: 0,
            changes: [0; 2],
            shared_changes: [0; 2],
            volatile: [false; 2],
            fast_timers: false,
            maps: crate::vram::Map::all(&[0; 0x250]),
            gx: Default::default(),
            redraw: u64::MAX >> 2 >> (62 - 41) | crate::drawing::SMALL | crate::drawing::MAPS,
            sound: Default::default(),
            rtc: Default::default(),
            busy: [0; 2],
            waiting: [false; 2],
            capturing: false,
            sent: vec![],
            affine: Default::default(),
            tcm: block(),
            queues: Default::default(),
            ram: block(),
            shared: block(),
            local: block(),
            io: [block(), block()],
            palette: vec![0; 2048],
            vram: vec![0; 656 * 1024],
            oam: vec![0; 2048],
            cp: [0; 16],
            itcm_end: 0,
            dtcm: [0; 2],
            halted: [false; 2],
            delay_until: [0; 2],
            again: false,
        }
    }
}
impl Memory {
    /// Start an affine background coordinate from its register.
    pub fn latch_affine(&mut self, engine: usize, layer: usize, axis: usize) {
        let at = engine * 4096 + 0x28 + layer * 16 + axis * 4;
        let value = i32::from_le_bytes(self.io[0][at..at + 4].try_into().unwrap());
        self.affine[engine][layer][axis] = value << 4 >> 4;
    }

    /// The geometry FIFO asks for data for as long as it has room.
    pub fn geometry_irq(&mut self) {
        self.gx.set_time(self.tick);
        if self.gx.wants_data() {
            self.io[0][0x216] |= 32;
        }
    }

    #[inline]
    /// The whole console sleeps, as with the lid closed, until the second CPU
    /// gets an interrupt.
    pub fn asleep(&self) -> bool {
        self.halted[1] && self.io[1][0x301] & SLEEP == SLEEP && !self.interrupted(1)
    }

    /// What the microphone hears now, in 12 bits: the middle is silence, and
    /// blowing is loud noise. It comes from the clock, so runs repeat.
    fn microphone(&self) -> u16 {
        if !self.blowing {
            return 0x800;
        }
        let mixed = (self.tick ^ self.tick >> 7).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (mixed >> 52) as u16
    }

    /// Hold the buttons in `pad`, as [`crate::console::Button`] has them.
    pub fn set_pad(&mut self, pad: u16) {
        for io in &mut self.io {
            let control = u16::from_le_bytes([io[0x132], io[0x133]]);
            let wanted = control & 1023;
            let asks = |held: u16| match control >> 14 {
                1 => held & wanted != 0,
                3 => held & wanted == wanted,
                _ => false,
            };
            let before = !u16::from_le_bytes([io[0x130], io[0x131]]) & 1023;
            io[0x130..0x132].copy_from_slice(&(!pad & 1023).to_le_bytes());
            io[0x136] = (io[0x136] & !3) | ((!pad >> 10) & 3) as u8;
            if asks(pad) && !asks(before) {
                io[0x215] |= 1 << 4;
            }
        }
        self.blowing = pad & Button::BLOW != 0;
        // Only the second CPU has the lid, and hears when it opens.
        let io = &mut self.io[1];
        let closed = pad & Button::LID != 0;
        if io[0x136] & 128 != 0 && !closed {
            io[0x216] |= 1 << 6;
        }
        io[0x136] = (io[0x136] & 127) | u8::from(closed) << 7;
    }

    pub fn interrupted(&self, cpu: usize) -> bool {
        let io = &self.io[cpu];
        let word = |at: usize| u32::from_le_bytes([io[at], io[at + 1], io[at + 2], io[at + 3]]);
        word(0x210) & word(0x214) != 0
    }

    /// Work out where the memory inside the ARM9 is.
    pub fn map_tcm(&mut self) {
        let on = |bit: u32| self.cp[1] >> bit & 1;
        self.dtcm = [self.cp[9] & 0xffffc000, on(16) * 16384];
        self.itcm_end = on(18) * 0x02000000;
    }
}
/// Which processor a bus belongs to: a number, or a type that fixes it so
/// that each CPU gets memory code of its own.
pub trait Cpu: Copy {
    fn index(self) -> usize;
}
impl Cpu for usize {
    #[inline(always)]
    fn index(self) -> usize {
        self
    }
}
#[derive(Clone, Copy)]
pub struct Nine;
impl Cpu for Nine {
    #[inline(always)]
    fn index(self) -> usize {
        0
    }
}
#[derive(Clone, Copy)]
pub struct Seven;
impl Cpu for Seven {
    #[inline(always)]
    fn index(self) -> usize {
        1
    }
}
pub struct Bus<'a, C: Cpu = usize>(pub &'a mut Memory, pub C);
impl<C: Cpu> Bus<'_, C> {
    /// Count a write that changed something.
    #[inline]
    fn note(&mut self, a: u32) {
        let i = self.1.index();
        let m = &mut self.0;
        m.changes[i] = m.changes[i].wrapping_add(1);
        if matches!(a >> 24, 5 | 7) {
            m.redraw |= crate::drawing::SMALL;
        }
        // The stacks are mostly in memory of the CPU's own.
        let own = if i == 0 {
            a < 0x02000000 || a.wrapping_sub(m.cp[9] & 0xffffc000) < 16384
        } else {
            (0x03800000..0x04000000).contains(&a)
        };
        if !own {
            m.shared_changes[i] = m.shared_changes[i].wrapping_add(1);
        }
    }
    /// Plain memory at an address, as a block and an offset into it. Video
    /// memory and the I/O registers have paths of their own.
    #[inline]
    fn flat(&mut self, a: u32) -> Option<(&mut [u8], usize)> {
        let i = a as usize;
        let m = &mut self.0;
        if self.1.index() == 0 {
            if a.wrapping_sub(m.dtcm[0]) < m.dtcm[1] {
                return Some((&mut m.tcm[..], 32768 + (i & 16383)));
            }
            if a < m.itcm_end {
                return Some((&mut m.tcm[..], i & 32767));
            }
        }
        Some(match a >> 24 {
            2 => (&mut m.ram[..], i & 0x3fffff),
            3 if self.1.index() == 1 && a >= 0x03800000 => (&mut m.local[..], i & 65535),
            3 => match (self.1.index(), m.io[0][0x247] & 3) {
                (0, 0) | (1, 3) => (&mut m.shared[..], i & 32767),
                (0, 1) | (1, 2) => (&mut m.shared[..], 16384 | (i & 16383)),
                (0, 2) | (1, 1) => (&mut m.shared[..], i & 16383),
                (1, 0) => (&mut m.local[..], i & 65535),
                _ => return None,
            },
            5 => (&mut m.palette, i & 2047),
            7 => (&mut m.oam, i & 2047),
            _ => return None,
        })
    }
    /// The memory that programs use most: `N` bytes at an aligned address in
    /// main memory or the memory inside a CPU. The same bytes as in [`Self::flat`].
    #[inline(always)]
    fn quick<const N: usize>(&mut self, a: u32) -> Option<&mut [u8; N]> {
        let i = a as usize & !(N - 1);
        let m = &mut *self.0;
        if self.1.index() == 0 {
            if a.wrapping_sub(m.dtcm[0]) < m.dtcm[1] {
                return Some(unit(&mut m.tcm[32768..], i & 16383));
            }
            if a < m.itcm_end {
                return Some(unit(&mut m.tcm[..32768], i & 32767));
            }
        } else if (0x03800000..0x04000000).contains(&a) {
            return Some(unit(&mut m.local[..], i & 65535));
        }
        (a >> 24 == 2).then(|| unit(&mut m.ram[..], i & 0x3fffff))
    }
    fn byte(&mut self, a: u32) -> Option<&mut u8> {
        if a >> 24 == 4 {
            return self.0.io[self.1.index()].get_mut(a as usize - 0x4000000);
        }
        self.flat(a).map(|(block, i)| &mut block[i])
    }

    /// The BIOS calls that sleep until the program's interrupt handler reports
    /// one of the interrupts in r1. If r0 is 1, earlier reports do not count.
    fn wait_for_interrupts(&mut self, vertical_blank: bool, r: &mut [u32; 16]) {
        let i = self.1.index();
        let reports = if i == 0 {
            (self.0.cp[9] & 0xffff_c000) + 0x3ff8
        } else {
            0x0380_fff8
        };
        let mut seen = self.load32(reports);
        if !std::mem::replace(&mut self.0.waiting[i], true) {
            if vertical_blank {
                (r[0], r[1]) = (1, 1);
            }
            self.store8(0x0400_0208, 1);
            if r[0] == 1 {
                seen &= !r[1];
                self.store32(reports, seen);
            }
        }
        if seen & r[1] != 0 {
            self.store32(reports, seen & !r[1]);
            self.0.waiting[i] = false;
        } else {
            self.0.halted[i] = true;
            self.0.again = true;
        }
    }

    /// A word for the geometry engine.
    #[inline]
    fn command(&mut self, a: u32, v: u32) {
        let now = self.now();
        let m = &mut *self.0;
        m.gx.set_time(now);
        m.gx.write(a & 0x1ff, v);
        // A full FIFO holds up the CPU.
        m.busy[0] += 2 * m.gx.make_room() as u32;
        // The engine is at `now` already.
        if m.gx.wants_data() {
            m.io[0][0x216] |= 32;
        }
    }
    /// Whether words sent by DMA to `a` all go to the geometry FIFO.
    pub fn is_geometry_fifo(&self, a: u32) -> bool {
        self.1.index() == 0 && a & !0x3f == 0x04000400 && !self.tightly_coupled(a)
    }
    /// One word of a DMA to the geometry FIFO.
    #[inline]
    pub fn send_geometry(&mut self, a: u32, v: u32) {
        self.note(a);
        self.command(a, v);
    }

    /// Whether an address is in the memory inside the ARM9.
    #[inline(always)]
    fn tightly_coupled(&self, a: u32) -> bool {
        let m = &self.0;
        a.wrapping_sub(m.dtcm[0]) < m.dtcm[1] || a < m.itcm_end
    }
    /// Count the clocks a data access takes. `next` follows the one before.
    /// The caches are not modelled. With them on, main memory is taken to be as
    /// fast as the memory inside the CPU. A lone write to video memory hardly
    /// waits, and half the wait of other ARM9 writes is hidden. Dearer guesses
    /// made the opening movie of Kirby Super Star Ultra drop pictures.
    #[inline(always)]
    fn charge(&mut self, a: u32, wide: bool, next: bool, write: bool) {
        let i = self.1.index();
        let region = a >> 24;
        self.0.busy[i] += if i == 0 {
            if self.tightly_coupled(a) {
                u32::from(next)
            } else if region == 2 && self.0.cp[1] & 4 != 0 {
                if next { 1 } else { 0 }
            } else {
                let (first, rest) = match region {
                    2 => (if wide { 20 } else { 18 }, 4),
                    5 | 6 => (if wide { 10 } else { 8 }, 4),
                    _ => (8, 2),
                };
                if next {
                    rest
                } else {
                    if write && region == 6 {
                        1
                    } else {
                        first >> u32::from(write)
                    }
                }
            }
        } else {
            match (region, wide) {
                (2, true) if next => 2,
                (2, true) => 9,
                (2, false) => 8,
                (5 | 6, true) => 2,
                _ => 1,
            }
        };
    }
    /// The same for an instruction.
    #[inline(always)]
    fn charge_fetch(&mut self, a: u32, wide: bool) {
        let i = self.1.index();
        self.0.busy[i] += if i == 0 {
            match a >> 24 {
                0 | 1 => 1,
                2 if self.0.cp[1] & 0x1000 != 0 => 1 + u32::from(a & 31 == 0),
                // Without the cache, Thumb code comes two at a time.
                2 => 9 << u32::from(wide),
                _ => 4 << u32::from(wide),
            }
        } else {
            1 + u32::from(wide && matches!(a >> 24, 2 | 6))
        };
    }
    /// Clocks for a DMA to move one unit from or to an address.
    pub fn charge_dma(&mut self, a: u32, wide: bool) {
        let i = self.1.index();
        let slow = wide && matches!(a >> 24, 2 | 5 | 6);
        self.0.busy[i] += (1 + u32::from(slow)) << (1 - i);
    }
    /// The bus tick this CPU has got to.
    fn now(&self) -> u64 {
        let i = self.1.index();
        self.0.tick + u64::from(self.0.busy[i] >> (1 - i))
    }
    #[inline]
    pub fn load8(&mut self, a: u32) -> u8 {
        // Registers and video memory come before the memory inside the ARM9.
        if a < 0x04000000
            && let Some(bytes) = self.quick::<1>(a)
        {
            return bytes[0];
        }
        self.load8_slow(a)
    }
    #[inline(never)]
    fn load8_slow(&mut self, a: u32) -> u8 {
        if self.1.index() == 1 && a == 0x04000241 {
            return self.0.io[0][0x247] & 3;
        }
        if let Some((view, offset)) = crate::vram::cpu_view(self.1.index(), a) {
            return self.0.maps[view as usize].read(&self.0.vram, offset);
        }
        if self.1.index() == 0 && (0x04000600..0x040006a4).contains(&a) {
            let now = self.now();
            self.0.gx.set_time(now);
            // While it works, its progress shows as time goes on.
            if self.0.gx.working() {
                self.0.volatile[0] = true;
            }
            return (self.0.gx.read(a & 0xffc) >> (a % 4 * 8)) as u8;
        }
        // A channel or a capture says whether it is still running.
        if self.1.index() == 1
            && (0x04000400..0x0400050a).contains(&a)
            && (a & 15 == 3 || a >= 0x04000508)
        {
            self.0.volatile[1] = true;
            self.0.run_sound();
        }
        if (0x04000100..0x04000110).contains(&a) && a & 2 == 0 {
            self.0.volatile[self.1.index()] = true;
            return self.0.timers[self.1.index()][(a as usize & 15) / 4].to_le_bytes()
                [a as usize & 1];
        }
        if a == 0x04000184 || a == 0x04000185 {
            let q = &self.0.queues[self.1.index() ^ usize::from(a & 1 != 0)];
            return (self.0.io[self.1.index()][a as usize & 8191] & !3)
                | u8::from(q.is_empty())
                | (u8::from(q.len() == 16) * 2);
        }
        self.byte(a).map_or(0, |v| *v)
    }
    #[inline]
    pub fn load16(&mut self, a: u32) -> u16 {
        let a = a & !1;
        if let Some(bytes) = self.quick(a) {
            return u16::from_le_bytes(*bytes);
        }
        self.load16_slow(a)
    }
    #[inline(never)]
    fn load16_slow(&mut self, a: u32) -> u16 {
        if let Some((block, i)) = self.flat(a) {
            return u16::from_le_bytes([block[i], block[i + 1]]);
        }
        if let Some((view, offset)) = crate::vram::cpu_view(self.1.index(), a) {
            return self.0.maps[view as usize].read16(&self.0.vram, offset);
        }
        u16::from_le_bytes(std::array::from_fn(|i| {
            self.load8(a.wrapping_add(i as u32))
        }))
    }
    #[inline]
    pub fn load32(&mut self, a: u32) -> u32 {
        let a = a & !3;
        if let Some(bytes) = self.quick(a) {
            return u32::from_le_bytes(*bytes);
        }
        self.load32_slow(a)
    }
    #[inline(never)]
    fn load32_slow(&mut self, a: u32) -> u32 {
        if let Some((block, i)) = self.flat(a) {
            return u32::from_le_bytes(block[i..i + 4].try_into().unwrap());
        }
        if a >> 24 == 6 {
            return u32::from(self.load16(a)) | u32::from(self.load16(a + 2)) << 16;
        }
        if (0x04100000..0x05000000).contains(&a) {
            self.0.volatile[self.1.index()] = true;
        }
        if a == 0x04100010 {
            return self.0.read_card(self.1.index());
        }
        if a == 0x04100000 {
            let io = &mut self.0.io[self.1.index()];
            if io[0x185] & 128 != 0 {
                if let Some(v) = self.0.queues[1 - self.1.index()].pop_front() {
                    io[0x18c..0x190].copy_from_slice(&v.to_le_bytes());
                    if self.0.queues[1 - self.1.index()].is_empty() {
                        let sender = &mut self.0.io[1 - self.1.index()];
                        if sender[0x184] & 4 != 0 {
                            sender[0x216] |= 2;
                        }
                    }
                    return v;
                } else {
                    io[0x185] |= 64
                }
            }
            return u32::from_le_bytes(io[0x18c..0x190].try_into().unwrap());
        }
        u32::from_le_bytes(std::array::from_fn(|i| {
            self.load8(a.wrapping_add(i as u32))
        }))
    }
    #[inline]
    pub fn store8(&mut self, a: u32, v: u8) {
        if let Some(bytes) = self.quick(a) {
            if std::mem::replace(bytes, [v]) != [v] {
                self.note(a);
            }
            return;
        }
        self.store8_slow(a, v)
    }
    #[inline(never)]
    fn store8_slow(&mut self, a: u32, v: u8) {
        if let Some((block, i)) = self.flat(a) {
            if std::mem::replace(&mut block[i], v) != v {
                self.note(a);
            }
            return;
        }
        self.note(a);
        if self.1.index() == 1 && (0x04000400..0x04000520).contains(&a) {
            self.0.write_sound(a as usize & 8191, v);
            return;
        }
        if matches!(a, 0x040001a2 | 0x040001a3) {
            if a == 0x040001a2 && self.0.io[self.1.index()][0x1a1] & 0xa0 == 0xa0 {
                self.0.backup_transfer(self.1.index(), v);
            }
            return;
        }
        if a == 0x040001a7 {
            let io = &mut self.0.io[self.1.index()];
            let start = v & !io[0x1a7] & 128 != 0 && io[0x1a1] & 0xa0 == 0x80;
            io[0x1a7] = v;
            if start {
                self.0.start_card(self.1.index());
            }
            return;
        }
        if a == 0x040001a6 {
            let flags = &mut self.0.io[self.1.index()][0x1a6];
            *flags = (*flags & 128) | (v & 127);
            return;
        }
        if self.1.index() == 0 && (0x04000280..0x040002c0).contains(&a) {
            self.0.write_math(a as usize & 8191, v);
            return;
        }
        if self.1.index() == 0 && a == 0x04000247 {
            self.0.io[0][0x247] = v & 3;
            return;
        }
        if self.1.index() == 1 && a == 0x04000241 {
            return;
        }
        if let Some((view, offset)) = crate::vram::cpu_view(self.1.index(), a) {
            for i in self.0.maps[view as usize].offsets(offset) {
                self.0.vram[i] = v;
                self.0.redraw |= 1 << (i / crate::vram::PAGE);
            }
            return;
        }
        if (0x040000bb..=0x040000df).contains(&a) && (a - 0x040000bb).is_multiple_of(12) {
            let i = (a as usize & 8191) - 11;
            let io = &mut self.0.io[self.1.index()];
            let start = v & !io[i + 11] & 128 != 0;
            io[i + 11] = v;
            if start && !self.0.dma_running {
                self.0.dma_channels[self.1.index()][(i - 0xb0) / 12] = crate::dma::Channel {
                    source: u32::from_le_bytes(io[i..i + 4].try_into().unwrap()),
                    dest: u32::from_le_bytes(io[i + 4..i + 8].try_into().unwrap()),
                };
                self.0.dma(self.1.index(), 0);
                self.0.dma_card(self.1.index());
            }
            return;
        }
        if (0x04000100..0x04000110).contains(&a) && a & 3 == 2 {
            let io = &mut self.0.io[self.1.index()];
            let at = a as usize & 8191;
            if v & 128 != 0 && io[at] & 128 == 0 {
                self.0.timers[self.1.index()][(at - 0x100) / 4] =
                    u16::from_le_bytes([io[at - 2], io[at - 1]]);
            }
            io[at] = v;
            self.0.fast_timers = self.0.timers_run_fast();
            return;
        }
        if self.1.index() == 0 && (0x04000240..0x0400024a).contains(&a) && a != 0x04000247 {
            // The maps take a while to work out.
            if std::mem::replace(&mut self.0.io[0][a as usize & 8191], v) != v {
                self.0.refresh();
            }
            return;
        }
        if self.1.index() == 0 && (0x04000600..0x04000604).contains(&a) {
            self.0.gx.write_status(a & 3, v);
            self.0.geometry_irq();
            return;
        }
        if a == 0x04000184 && v & 8 != 0 {
            self.0.queues[self.1.index()].clear()
        }
        if a == 0x04000185 {
            let p = &mut self.0.io[self.1.index()][0x185];
            *p = (v & 0x84) | (*p & !v & 64);
            return;
        }
        if (0x04000214..0x04000218).contains(&a) {
            self.0.io[self.1.index()][a as usize & 8191] &= !v;
            if a == 0x04000216 {
                self.0.geometry_irq();
            }
            return;
        }
        if self.1.index() == 1 && a == 0x040001c1 {
            self.0.spi.select(v);
        }
        if self.1.index() == 1 && a == 0x040001c2 && self.0.io[1][0x1c1] & 3 < 2 {
            let control = self.0.io[1][0x1c1];
            self.0.io[1][0x1c2] = self.0.spi.transfer(control, v);
            if control & 0xc0 == 0xc0 {
                self.0.io[1][0x216] |= 128;
            }
            return;
        }
        if a == 0x040001c2 && self.1.index() == 1 && self.0.io[1][0x1c1] & 3 == 2 {
            let (x, y) = self.0.touch.unwrap_or_default();
            let sound = self.0.microphone();
            self.0.listened |= v & 0xf0 == 0xe0;
            let io = &mut self.0.io[1];
            // The end of the last answer comes while the next is asked for.
            io[0x1c2] = io[0x1c4];
            if v & 128 != 0 {
                let raw = match (v >> 4) & 7 {
                    1 => u16::from(y) * 16,
                    5 => u16::from(x) * 16,
                    6 => sound,
                    _ => 0,
                };
                io[0x1c4..0x1c6].copy_from_slice(&(raw << 3).to_be_bytes());
            } else {
                io[0x1c4] = io[0x1c5];
                io[0x1c5] = 0;
            }
            if io[0x1c1] & 0xc0 == 0xc0 {
                io[0x216] |= 128;
            }
            return;
        }
        if a == 0x04000181 {
            self.0.io[self.1.index()][0x181] = v & 0x4f;
            let other = &mut self.0.io[1 - self.1.index()];
            other[0x180] = v & 15;
            if v & 32 != 0 && other[0x181] & 64 != 0 {
                other[0x216] |= 1;
            }
            return;
        }
        if (0x04000068..0x0400006c).contains(&a) && self.1.index() == 0 {
            let at = a as usize & 8191;
            self.0.io[0][at] = v;
            if at & 1 != 0 && self.0.sent.len() < 256 {
                let half = u16::from_le_bytes([self.0.io[0][at - 1], v]);
                self.0.sent.push(half);
            }
            return;
        }
        if a == 0x04000138 && self.1.index() == 1 {
            self.0.io[1][0x138] = self.0.rtc.write(v, self.0.tick);
            return;
        }
        if a == 0x04000301 && self.1.index() == 1 && v & 0x80 != 0 {
            self.0.halted[1] = true
        }
        if self.1.index() == 0 && matches!(a & 0xffff_eff0, 0x04000020 | 0x04000030) && a & 8 != 0 {
            let at = a as usize & 8191;
            self.0.io[0][at] = v;
            self.0
                .latch_affine(at / 4096, (at >> 4 & 3) - 2, at >> 2 & 1);
            return;
        }
        if a != 0x04000180
            && let Some(p) = self.byte(a)
        {
            *p = v
        }
    }
    #[inline]
    pub fn store16(&mut self, a: u32, v: u16) {
        let a = a & !1;
        if let Some(bytes) = self.quick(a) {
            let new = v.to_le_bytes();
            if std::mem::replace(bytes, new) != new {
                self.note(a);
            }
            return;
        }
        self.store16_slow(a, v)
    }
    #[inline(never)]
    fn store16_slow(&mut self, a: u32, v: u16) {
        if let Some((block, i)) = self.flat(a) {
            let old = std::mem::replace(
                <&mut [u8; 2]>::try_from(&mut block[i..i + 2]).unwrap(),
                v.to_le_bytes(),
            );
            if old != v.to_le_bytes() {
                self.note(a);
            }
            return;
        }
        self.note(a);
        if let Some((view, offset)) = crate::vram::cpu_view(self.1.index(), a) {
            for i in self.0.maps[view as usize].offsets(offset) {
                self.0.vram[i..i + 2].copy_from_slice(&v.to_le_bytes());
                self.0.redraw |= 1 << (i / crate::vram::PAGE);
            }
            return;
        }
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.store8(a.wrapping_add(i as u32), b)
        }
    }
    #[inline]
    pub fn store32(&mut self, a: u32, v: u32) {
        let a = a & !3;
        if let Some(bytes) = self.quick(a) {
            let new = v.to_le_bytes();
            if std::mem::replace(bytes, new) != new {
                self.note(a);
            }
            return;
        }
        self.store32_slow(a, v)
    }
    #[inline(never)]
    fn store32_slow(&mut self, a: u32, v: u32) {
        if let Some((block, i)) = self.flat(a) {
            let old = std::mem::replace(
                <&mut [u8; 4]>::try_from(&mut block[i..i + 4]).unwrap(),
                v.to_le_bytes(),
            );
            if old != v.to_le_bytes() {
                self.note(a);
            }
            return;
        }
        if a >> 24 == 6 {
            self.store16(a, v as u16);
            self.store16(a + 2, (v >> 16) as u16);
            return;
        }
        self.note(a);
        if self.1.index() == 0 && (0x04000400..0x04000600).contains(&a) {
            self.command(a, v);
            return;
        }
        if a == 0x04000188 {
            let q = &mut self.0.queues[self.1.index()];
            if self.0.io[self.1.index()][0x185] & 128 != 0 {
                if q.len() < 16 {
                    if q.is_empty() && self.0.io[1 - self.1.index()][0x185] & 4 != 0 {
                        self.0.io[1 - self.1.index()][0x216] |= 4
                    }
                    q.push_back(v)
                } else {
                    self.0.io[self.1.index()][0x185] |= 64
                }
            }
            return;
        }
        for (i, b) in v.to_le_bytes().into_iter().enumerate() {
            self.store8(a.wrapping_add(i as u32), b)
        }
    }
}
impl<C: Cpu> ArmBus for Bus<'_, C> {
    fn arm9(&self) -> bool {
        self.1.index() == 0
    }
    fn cp15(&mut self, i: u32, v: u32) -> u32 {
        let mut n = (i >> 16 & 15) as usize;
        if n == 9 && i & 0xef == 0x21 {
            n = 10
        }
        if i & 0x100000 == 0 {
            self.0.cp[n] = v;
            self.0.map_tcm();
            if n != 7 {
                self.note(0);
            }
            // Wait for interrupt: c7, c0, 4 and its older form c7, c8, 2.
            if matches!(i & 0xf00ef, 0x70080 | 0x70048) {
                self.0.halted[0] = true
            }
        }
        if n == 0 { 0x41059461 } else { self.0.cp[n] }
    }
    fn swi_again(&mut self) -> bool {
        std::mem::take(&mut self.0.again)
    }
    fn swi(&mut self, n: u32, r: &mut [u32; 16]) -> bool {
        let n = if n > 255 { n >> 16 } else { n };
        if matches!(n, 3..=5 | 8) {
            self.0.volatile[self.1.index()] = true;
        }
        if n == 3 {
            // WaitByLoop consumes four CPU clocks per positive iteration.
            let left = (r[0] as i32).max(1);
            let now = left.min(64);
            self.0.delay_until[self.1.index()] = self.0.tick + now as u64 * [2, 4][self.1.index()];
            r[0] = (left - now) as u32;
            self.0.again = left > now;
            true
        } else if n == 8 && self.1.index() == 1 {
            let target: u16 = if r[0] == 0 { 0 } else { 0x200 };
            let current = self.read16(0x04000504) & 0x3ff;
            self.write16(0x04000504, target);
            self.0.delay_until[1] =
                self.0.tick + u64::from(current.abs_diff(target)) * u64::from(r[1]);
            true
        } else if matches!(n, 4 | 5) {
            self.wait_for_interrupts(n == 5, r);
            true
        } else if n == 6 || n == 7 && self.1.index() == 1 {
            self.0.halted[self.1.index()] = true;
            if n == 7 {
                self.0.io[1][0x301] = SLEEP;
            }
            true
        } else {
            // The BIOS returns from calls it does not know.
            crate::bios::call(self, n, r);
            true
        }
    }
    #[inline]
    fn read8(&mut self, a: u32) -> u8 {
        self.charge(a, false, false, false);
        self.load8(a)
    }
    #[inline]
    fn read16(&mut self, a: u32) -> u16 {
        self.charge(a, false, false, false);
        self.load16(a)
    }
    #[inline]
    fn read32(&mut self, a: u32) -> u32 {
        self.charge(a, true, false, false);
        self.load32(a)
    }
    #[inline]
    fn read32_next(&mut self, a: u32) -> u32 {
        self.charge(a, true, true, false);
        self.load32(a)
    }
    #[inline]
    fn write8(&mut self, a: u32, v: u8) {
        self.charge(a, false, false, true);
        self.store8(a, v)
    }
    #[inline]
    fn write16(&mut self, a: u32, v: u16) {
        self.charge(a, false, false, true);
        self.store16(a, v)
    }
    #[inline]
    fn write32(&mut self, a: u32, v: u32) {
        self.charge(a, true, false, true);
        self.store32(a, v)
    }
    #[inline]
    fn write32_next(&mut self, a: u32, v: u32) {
        self.charge(a, true, true, true);
        self.store32(a, v)
    }
    #[inline]
    fn fetch16(&mut self, a: u32) -> u16 {
        self.charge_fetch(a, false);
        self.load16(a)
    }
    #[inline]
    fn fetch32(&mut self, a: u32) -> u32 {
        self.charge_fetch(a, true);
        self.load32(a)
    }
    #[inline]
    fn jump(&mut self, a: u32) {
        // The first word of a run from main memory is the slow one.
        if self.1.index() == 1 && a >> 24 == 2 {
            self.0.busy[1] += 7;
        }
    }
    #[inline]
    fn idle(&mut self, cycles: u32) {
        // The ARM9 mostly goes on with the next instruction meanwhile.
        if self.1.index() == 1 {
            self.0.busy[1] += cycles;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_wram_follows_bank_control() {
        let mut m = Memory::default();
        let base = 0x0300_0000;
        let mut arm9 = Bus(&mut m, 0);
        arm9.write8(base, 12);
        arm9.write8(base + 0x4000, 23);
        arm9.write8(0x04000247, 1);
        assert_eq!(arm9.read8(base), 23);
        let mut arm7 = Bus(&mut m, 1);
        assert_eq!(arm7.read8(0x04000241), 1);
        assert_eq!(arm7.read8(base + 0x4000), 12);
        Bus(&mut m, 0).write8(0x04000247, 3);
        assert_eq!(Bus(&mut m, 0).read8(base), 0);
        assert_eq!(Bus(&mut m, 1).read8(base + 0x4000), 23);
    }

    #[test]
    fn memory_inside_the_arm9_moves_over_main_memory() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        let at = 0x0200_4000;
        bus.write32(at, 1);
        bus.cp15(0xe09_0f11, at);
        bus.cp15(0xe01_0f10, 1 << 16);
        assert_eq!(bus.read32(at), 0);
        bus.write32(at, 2);
        bus.write8(at + 4, 3);
        assert_eq!((bus.read16(at), bus.read8(at + 4)), (2, 3));
        assert_eq!(Bus(&mut m, 1).read32(at), 1);
        let mut bus = Bus(&mut m, 0);
        bus.cp15(0xe01_0f10, 0);
        assert_eq!((bus.read32(at), bus.read8(at + 4)), (1, 0));
    }

    #[test]
    fn fifo() {
        let mut m = Memory::default();
        for i in 0..2 {
            Bus(&mut m, i).write16(0x4000184, 0x8000)
        }
        for i in 0..17 {
            Bus(&mut m, 0).write32(0x4000188, i)
        }
        let mut rx = Bus(&mut m, 1);
        assert_eq!(rx.read16(0x4000184) & 0x300, 0x200);
        for i in 0..16 {
            assert_eq!(rx.read32(0x4100000), i)
        }
        assert_eq!(rx.read32(0x4100000), 15);
        assert_ne!(rx.read16(0x4000184) & 0x4000, 0);
        rx.write16(0x4000184, 0xc000);
        assert_eq!(rx.read16(0x4000184) & 0x4000, 0);
    }
    #[test]
    fn ipc_interrupts_reach_the_armed_peer() {
        let mut m = Memory::default();
        Bus(&mut m, 1).write8(0x04000181, 64);
        Bus(&mut m, 0).write8(0x04000181, 0x2b);
        assert_eq!(Bus(&mut m, 1).read8(0x04000180), 11);
        assert_eq!(Bus(&mut m, 0).read8(0x04000181), 11);
        assert_eq!(m.io[1][0x216], 1);
        Bus(&mut m, 0).write16(0x04000184, 0x8004);
        Bus(&mut m, 1).write16(0x04000184, 0x8400);
        Bus(&mut m, 0).write32(0x04000188, 123);
        assert_eq!(m.io[1][0x216], 5);
        assert_eq!(Bus(&mut m, 1).read32(0x04100000), 123);
        assert_eq!(m.io[0][0x216], 2);
    }

    #[test]
    fn wait_for_interrupt_halts_the_arm9() {
        let mut m = Memory::default();
        Bus(&mut m, 0).cp15(0xe07_0f9a, 0); // Drain the write buffer.
        assert!(!m.halted[0]);
        Bus(&mut m, 0).cp15(0xe07_0f90, 0);
        assert!(m.halted[0]);
    }

    #[test]
    fn the_microphone_hears_silence_or_blowing() {
        let mut m = Memory::default();
        let mut listen = |blow: u16| {
            m.set_pad(blow);
            (0..200)
                .map(|_| {
                    m.tick += 2000;
                    let mut bus = Bus(&mut m, 1);
                    bus.write16(0x40001c0, 0x8a00);
                    bus.write8(0x40001c2, 0xe4);
                    // The second half comes with the next question.
                    let bytes = [0, 0xe4].map(|v| {
                        bus.write8(0x40001c2, v);
                        bus.read8(0x40001c2)
                    });
                    u16::from_be_bytes(bytes) >> 3
                })
                .collect::<Vec<_>>()
        };
        assert!(listen(0).iter().all(|&v| v == 0x800));
        let loud = listen(Button::BLOW);
        let far = |v: &&u16| v.abs_diff(0x800) > 0x400;
        assert!((60..140).contains(&loud.iter().filter(far).count()));
        assert!(loud.iter().all(|&v| v < 0x1000));
        assert!(m.listened);
    }

    #[test]
    fn opening_the_lid_and_chosen_keys_interrupt() {
        let mut m = Memory::default();
        let lid = |m: &Memory| (m.io[1][0x136] >> 7, m.io[1][0x216] >> 6 & 1);
        m.set_pad(0);
        assert_eq!(lid(&m), (0, 0));
        m.set_pad(Button::LID);
        assert_eq!(lid(&m), (1, 0));
        m.set_pad(0);
        assert_eq!(lid(&m), (0, 1));

        let mut press = |control: u16, pad: u16| {
            m.set_pad(0);
            m.io[0][0x215] = 0;
            m.io[0][0x132..0x134].copy_from_slice(&control.to_le_bytes());
            m.set_pad(pad);
            m.io[0][0x215] >> 4 & 1
        };
        let both = Button::A | Button::START;
        assert_eq!(press(both, both), 0, "not asked for");
        assert_eq!(press(0x4000 | both, Button::A), 1, "either");
        assert_eq!(press(0xc000 | both, Button::A), 0, "one of both");
        assert_eq!(press(0xc000 | both, both), 1, "both");
    }

    #[test]
    fn touch_spi() {
        let mut m = Memory {
            touch: Some((174, 130)),
            ..Default::default()
        };
        let mut bus = Bus(&mut m, 1);
        bus.write16(0x40001c0, 0x8a00);
        for (cmd, value) in [(0xd0, 174), (0x90, 130)] {
            bus.write8(0x40001c2, cmd);
            let bytes = std::array::from_fn(|_| {
                bus.write8(0x40001c2, 0);
                bus.read8(0x40001c2)
            });
            assert_eq!(u16::from_be_bytes(bytes) >> 7, value)
        }
    }
    #[test]
    fn arm7_sound_bias_updates_the_register_and_delays() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 1);
        let mut regs = [0; 16];
        regs[0] = 1;
        regs[1] = 2;
        assert!(bus.swi(8, &mut regs));
        assert_eq!(bus.read16(0x04000504), 0x200);
        assert_eq!(m.delay_until[1], 1024);
    }

    #[test]
    fn bios() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        let mut r = [0; 16];
        r[0] = 27;
        r[1] = 4;
        assert!(bus.swi(9, &mut r));
        assert_eq!(&r[..2], &[6, 3]);
        r[0] = 0x02000000;
        r[1] = r[0] + 16;
        r[2] = 0x05000002;
        bus.write32(r[0], 123);
        assert!(bus.swi(11, &mut r));
        assert_eq!(bus.read32(r[1] + 4), 123);
    }
}
