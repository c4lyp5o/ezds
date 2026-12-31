//! The running DS as the front ends see it.
use crate::{
    arm7::{Arm7, ArmBus, MODE_SYS, T},
    cartridge, cheat,
    drawing::Drawing,
    frame::Frame,
    machine::{Bus, Cpu, Memory, Nine, Seven},
    state::{Reader, Writer},
};
use std::sync::Arc;

/// How many bus clocks one CPU runs before the other catches up.
const SLICE: u64 = 8;
/// CPU clocks to a bus clock.
const CLOCKS: [u64; 2] = [2, 1];
/// Steps after a line event in which a CPU may turn out to be waiting.
const PROBE: u32 = 600;

/// Watches for a CPU that comes back to a state it was in, having changed
/// nothing. It then only repeats itself until something else moves.
#[derive(Default)]
struct Probe {
    start: Option<(Arm7, u32)>,
    left: u32,
    /// What the other CPU had changed when this one began to wait.
    seen: u32,
    parked: bool,
}

pub struct Console {
    probes: [Probe; 2],
    cpu: [Arm7; 2],
    mem: Memory,
    frame: Frame,
    drawing: Drawing,
    id: u32,
    cheats: Vec<Vec<cheat::Code>>,
}
impl Probe {
    /// Look at the CPU after a step. True once it is known to be waiting.
    fn step(&mut self, cpu: &Arm7, m: &mut Memory, i: usize) -> bool {
        self.left -= 1;
        let Some((start, changes)) = &self.start else {
            self.start = Some((cpu.clone(), m.changes[i]));
            self.seen = m.shared_changes[1 - i];
            m.volatile[i] = false;
            return false;
        };
        if m.changes[i] != *changes
            || m.volatile[i]
            || self.seen != m.shared_changes[1 - i]
            || m.halted[i]
        {
            // Start again from here.
            self.start = None;
            return false;
        }
        self.parked = cpu.r[15] == start.r[15] && cpu == start;
        self.parked
    }
}

impl Console {
    pub fn from_image(data: &[u8]) -> Result<Self, String> {
        Self::from_rom(data.to_vec())
    }

    pub fn from_rom(data: Vec<u8>) -> Result<Self, String> {
        Self::power_on(data.into())
    }

    /// Switch the console off and on. The game's save, the clock's time and
    /// the cheats stay.
    pub fn reset(&mut self) -> Result<(), String> {
        let mut new = Self::power_on(self.mem.rom.clone())?;
        new.mem.backup = self.mem.backup.clone();
        new.mem.backup.power_off();
        new.mem.sound.wanted = self.mem.sound.wanted;
        new.cheats = std::mem::take(&mut self.cheats);
        // Its graphics chip stays on.
        std::mem::swap(&mut new.drawing, &mut self.drawing);
        new.drawing.reset();
        *self = new;
        Ok(())
    }

    fn power_on(data: Arc<Vec<u8>>) -> Result<Self, String> {
        let mut mem = Memory::default();
        mem.ram[0x3ffe00..].copy_from_slice(data.get(..512).ok_or("truncated header")?);
        mem.ram[0x3ffc80..0x3ffcf0].copy_from_slice(&crate::spi::settings()[..0x70]);
        let chip_id = crate::card::chip_id(&data).to_le_bytes();
        for base in [0x3ff800, 0x3ffc00] {
            mem.ram[base..base + 4].copy_from_slice(&chip_id);
            mem.ram[base + 4..base + 8].copy_from_slice(&chip_id);
            mem.ram[base + 8..base + 10].copy_from_slice(&data[0x15e..0x160]);
            mem.ram[base + 10..base + 12].copy_from_slice(&data[0x6c..0x6e]);
        }
        let mut cpu = [Arm7::new(), Arm7::new()];
        mem.io[0][0x247] = 3;
        mem.io[0][0x305] = 128;
        for (i, c) in cpu.iter_mut().enumerate() {
            let p = cartridge::program(&data, i)?;
            c.write_cpsr(MODE_SYS | if p.entry & 1 != 0 { T } else { 0 });
            c.r[13] = [0x023ff000, 0x0380fd80][i];
            c.branch(p.entry);
            let mut b = Bus(&mut mem, i);
            for (j, &v) in p.bytes.iter().enumerate() {
                b.write8(p.address + j as u32, v)
            }
            b.write8(0x04000300, 1);
            b.write16(0x04000130, 1023);
            b.write16(0x04000136, 0x7f);
        }
        mem.refresh();
        let id = crate::romzip::crc32(&data);
        mem.rom = data;
        Ok(Self {
            probes: Default::default(),
            cpu,
            mem,
            frame: Frame::new(0),
            drawing: Drawing::default(),
            id,
            cheats: vec![],
        })
    }
    pub fn frame(&self) -> &Frame {
        &self.frame
    }
    /// Draw 3D on the graphics chip, `scale` times finer: one of
    /// [`crate::accel::SCALES`]. After an error it is off.
    pub fn accelerate(&mut self, scale: u32) -> Result<(), String> {
        self.drawing.accelerate(scale)
    }
    pub fn set_pad(&mut self, pad: u16) {
        self.mem.set_pad(pad);
    }
    /// The game has listened to the microphone since it started.
    pub fn listens(&self) -> bool {
        self.mem.listened
    }
    /// The end of the next slice, or if both CPUs are asleep, the next tick
    /// at which anything can happen.
    fn next_tick(&self) -> u64 {
        let m = &self.mem;
        let mut next = u64::MAX;
        for i in 0..2 {
            if m.interrupted(i) || (!m.halted[i] && !self.parked(i) && m.delay_until[i] <= m.tick) {
                let ahead = u64::from(m.busy[i]) / CLOCKS[i];
                if ahead < SLICE {
                    return (m.tick | (SLICE - 1)) + 1;
                }
                next = next.min(m.tick + ahead);
            }
            if !m.halted[i] && m.delay_until[i] > m.tick {
                next = next.min(m.delay_until[i]);
            }
        }
        next.min(m.next_timer_tick())
    }
    fn parked(&self, i: usize) -> bool {
        self.probes[i].parked && self.probes[i].seen == self.mem.shared_changes[1 - i]
    }

    /// Give a CPU the `passed` bus clocks, of which it works in the last few.
    fn run_cpu<C: Cpu>(&mut self, which: C, passed: u64) {
        let i = which.index();
        let slice = passed.min(SLICE);
        let rest = |busy: u32, ticks: u64| u64::from(busy).saturating_sub(ticks * CLOCKS[i]) as u32;
        self.mem.busy[i] = rest(self.mem.busy[i], passed - slice);
        let clocks = (slice * CLOCKS[i]) as u32;
        if self.mem.busy[i] < clocks {
            self.run_clocks(which, clocks);
        }
        self.mem.busy[i] = rest(self.mem.busy[i], slice);
    }

    fn run_clocks<C: Cpu>(&mut self, which: C, clocks: u32) {
        let i = which.index();
        let cpu = &mut self.cpu[i];
        let mut bus = Bus(&mut self.mem, which);
        let interrupted = bus.0.interrupted(i);
        if interrupted {
            bus.0.halted[i] = false;
            if i == 1 {
                bus.0.io[1][0x301] = 0;
            }
            if bus.0.io[i][0x208] & 1 != 0 {
                crate::bios::enter_irq(cpu, &mut bus);
            }
        }
        let probe = &mut self.probes[i];
        let others = bus.0.shared_changes[1 - i];
        if probe.parked {
            if probe.seen == others && !interrupted {
                return;
            }
            probe.parked = false;
        }
        while bus.0.busy[i] < clocks {
            if bus.0.halted[i] || bus.0.tick < bus.0.delay_until[i] {
                break;
            }
            cpu.step(&mut bus);
            crate::bios::leave_irq(cpu, &mut bus);
            if probe.left != 0 && probe.step(cpu, bus.0, i) {
                return;
            }
        }
    }
    pub fn run_frame(&mut self) {
        if self.mem.asleep() {
            // Everything stands still, and the last picture stays.
            self.mem.sound.silence();
            self.frame.number += 1;
            return;
        }
        for codes in &self.cheats {
            // As the second CPU: only it sees the X and Y buttons.
            cheat::apply(codes, &mut Bus(&mut self.mem, 1));
        }
        let picture = self.frame.take();
        self.drawing.start(&mut self.mem, picture);
        for y in 0..263u16 {
            if y == 192 {
                self.mem.gx.swap(self.mem.tick);
                self.mem.geometry_irq();
                for cpu in 0..2 {
                    self.mem.dma(cpu, 1);
                }
                self.mem.stop_dma(4);
            }
            // "The start of the display" is two lines late.
            match y {
                2..194 => self.mem.dma(0, 3),
                194 => self.mem.stop_dma(3),
                _ => (),
            }
            for io in &mut self.mem.io {
                io[6..8].copy_from_slice(&y.to_le_bytes());
                let compare = u16::from(io[5]) | (u16::from(io[4] & 128) << 1);
                let matched = y == compare;
                io[4] = (io[4] & !7) | u8::from((192..262).contains(&y)) | (u8::from(matched) << 2);
                if y == 192 && io[4] & 8 != 0 {
                    io[0x214] |= 1;
                }
                if matched && io[4] & 32 != 0 {
                    io[0x214] |= 4;
                }
            }
            for (blank, ticks) in [(false, 1606), (true, 524)] {
                if blank {
                    if y < 192 {
                        self.mem.dma(0, 2);
                        let capturing = self.mem.capturing;
                        self.drawing.line(&mut self.mem, y as usize);
                        // The program may use the captured picture from here.
                        if y == 191 && capturing {
                            self.frame.put(self.drawing.finish(&mut self.mem));
                        }
                    }
                    for io in &mut self.mem.io {
                        io[4] |= 2;
                        if io[4] & 16 != 0 {
                            io[0x214] |= 2;
                        }
                    }
                }
                // Whatever a waiting CPU looks at may have changed here.
                self.probes = std::array::from_fn(|_| Probe {
                    left: PROBE,
                    ..Probe::default()
                });
                let end = self.mem.tick + ticks;
                while self.mem.tick < end {
                    let next = self.next_tick().min(end);
                    let passed = next - self.mem.tick;
                    let from = std::mem::replace(&mut self.mem.tick, next);
                    self.mem.run_timers(from);
                    if self.mem.gx.irq_on() {
                        self.mem.geometry_irq();
                    }
                    if !self.mem.asleep() {
                        self.run_cpu(Nine, passed);
                    }
                    self.run_cpu(Seven, passed);
                }
                self.mem.run_sound();
            }
        }
        if self.frame.pixels.is_empty() {
            self.frame.put(self.drawing.finish(&mut self.mem));
        }
        self.frame.number += 1;
    }
    /// Set the clock to `now`, seconds since 1970 in local time. Until then it
    /// starts at a fixed date, so that runs can be repeated.
    pub fn set_clock(&mut self, now: u64) {
        self.mem.rtc.set(now, self.mem.tick);
    }
    /// For tests.
    #[doc(hidden)]
    pub fn peek(&mut self, a: u32) -> u32 {
        Bus(&mut self.mem, 0).load32(a)
    }
    /// For tests.
    #[doc(hidden)]
    pub fn poke(&mut self, a: u32, v: u32) {
        Bus(&mut self.mem, 0).store32(a, v)
    }
    /// For tests.
    #[doc(hidden)]
    pub fn lid_closed(&self) -> bool {
        self.mem.io[1][0x136] & 128 != 0
    }
    /// For tests.
    #[doc(hidden)]
    pub fn change_backup(&mut self, data: &[u8]) {
        self.mem.backup.insert(data).unwrap();
        self.mem.backup.set_changed(true);
    }
    /// The cheats to run before every frame.
    pub fn set_cheats(&mut self, cheats: Vec<Vec<cheat::Code>>) {
        self.cheats = cheats;
    }
    /// Append the sound made since the last call to `out`, in stereo at
    /// [`crate::sound::RATE`].
    pub fn drain_into(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.mem.sound.samples);
    }
    /// Whether to keep the sound for [`Self::drain_into`]. What has not been
    /// taken is dropped when this is turned off.
    pub fn set_capture(&mut self, on: bool) {
        self.mem.sound.wanted = on;
        if !on {
            self.mem.sound.samples.clear();
        }
    }
    /// The game's own save. Empty until it writes one.
    pub fn backup(&self) -> &[u8] {
        self.mem.backup.data()
    }
    /// Put a [`Self::backup`] back. Do this before the game runs.
    pub fn load_backup(&mut self, data: &[u8]) -> Result<(), String> {
        self.mem.backup.insert(data)
    }
    /// Load the save file at `path`; a missing one is a new game.
    pub fn read_backup(&mut self, path: &std::path::Path) -> Result<(), String> {
        match std::fs::read(path) {
            Ok(data) => self.load_backup(&data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
        .map_err(|e| format!("{}: {e}", path.display()))
    }
    /// Write the save file if the game has saved since the last time.
    pub fn write_backup(&mut self, path: &std::path::Path) -> Result<(), String> {
        if self.mem.backup.changed() {
            crate::ui::config::write_file(path, self.backup())
                .map_err(|e| format!("{}: {e}", path.display()))?;
            self.mem.backup.set_changed(false);
        }
        Ok(())
    }
    /// [`Self::load`] a state the player chose. It brings its own save, so one
    /// that it replaces goes to the file `aside` first.
    pub fn load_keeping(&mut self, state: &[u8], aside: &std::path::Path) -> Result<(), String> {
        let before = self.save();
        let save = self.backup().to_vec();
        self.load(state)?;
        // A chip nobody wrote to is no loss, and must not push out one that is.
        let blank = save.iter().all(|&b| b == 0xff);
        if !blank && save != self.backup() {
            crate::ui::config::write_file(aside, &save).map_err(|e| {
                let undone = self.load(&before).err().unwrap_or_default();
                format!("{}: {e}{undone}", aside.display())
            })?;
        }
        Ok(())
    }
    /// Change places between the save and the one in `aside`, and start again:
    /// games read their save when they start.
    pub fn swap_backup(&mut self, aside: &std::path::Path) -> Result<(), String> {
        let say = |e: std::io::Error| format!("{}: {e}", aside.display());
        let other = match std::fs::read(aside) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err("No state has replaced a save".into());
            }
            r => r.map_err(say)?,
        };
        // Is it a save at all?
        crate::backup::Backup::default().insert(&other)?;
        crate::ui::config::write_file(aside, self.backup()).map_err(say)?;
        self.change_backup(&other);
        self.reset()
    }
    pub fn save(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(b"EZDS10");
        w.u32(self.id);
        w.u64(self.frame.number);
        for c in &self.cpu {
            c.save(&mut w)
        }
        let m = &self.mem;
        w.u64(m.tick);
        for time in m.delay_until {
            w.u64(time);
        }
        for c in m.dma_channels.iter().flatten() {
            w.u32(c.source);
            w.u32(c.dest);
        }
        for timer in m.timers {
            w.u16s(&timer);
        }
        for data in [
            &m.tcm[..],
            &m.ram[..],
            &m.shared[..],
            &m.local[..],
            &m.io[0][..],
            &m.io[1][..],
            &m.palette,
            &m.vram,
            &m.oam,
        ] {
            w.bytes(data)
        }
        for q in &m.queues {
            w.u8(q.len() as u8);
            for &v in q {
                w.u32(v)
            }
        }
        w.bool(m.touch.is_some());
        let (x, y) = m.touch.unwrap_or_default();
        w.u8(x);
        w.u8(y);
        for v in m.cp {
            w.u32(v)
        }
        for h in m.halted {
            w.bool(h)
        }
        w.u32s(&self.frame.pixels);
        m.spi.save(&mut w);
        for card in &m.card {
            card.save(&mut w);
        }
        w.bool(m.infrared_passed);
        m.backup.save(&mut w);
        m.gx.save(&mut w);
        m.spi.save_chip(&mut w);
        m.sound.save(&mut w);
        m.rtc.save(&mut w);
        for i in 0..2 {
            w.bool(m.waiting[i]);
            w.u32(m.busy[i]);
        }
        m.gx.save_times(&mut w);
        w.bytes
    }
    pub fn load(&mut self, data: &[u8]) -> Result<(), String> {
        let mut r = Reader::new(data);
        let version = match r.bytes(6)? {
            [b'E', b'Z', b'D', b'S', b'0', n @ b'3'..=b'9'] => n - b'0',
            b"EZDS10" => 10,
            _ => 0,
        };
        if version == 0 || r.u32()? != self.id {
            return Err("wrong game or state version".into());
        }
        let number = r.u64()?;
        let mut cpu = self.cpu.clone();
        for c in &mut cpu {
            c.load(&mut r)?
        }
        let mut m = Memory {
            tick: r.u64()?,
            rom: self.mem.rom.clone(),
            ..Memory::default()
        };
        if version >= 4 {
            for time in &mut m.delay_until {
                *time = r.u64()?;
            }
        }
        for c in m.dma_channels.iter_mut().flatten() {
            c.source = r.u32()?;
            c.dest = r.u32()?;
        }
        for count in m.timers.iter_mut().flatten() {
            *count = r.u16()?;
        }
        let [a, b] = &mut m.io;
        for v in [
            &mut m.tcm[..],
            &mut m.ram[..],
            &mut m.shared[..],
            &mut m.local[..],
            &mut a[..],
            &mut b[..],
            &mut m.palette,
            &mut m.vram,
            &mut m.oam,
        ] {
            let n = v.len();
            v.copy_from_slice(r.bytes(n)?)
        }
        for q in &mut m.queues {
            let n = r.u8()?;
            if n > 16 {
                return Err("bad FIFO length".into());
            }
            for _ in 0..n {
                q.push_back(r.u32()?)
            }
        }
        m.touch = r.bool()?.then_some((r.u8()?, r.u8()?));
        for v in &mut m.cp {
            *v = r.u32()?
        }
        for h in &mut m.halted {
            *h = r.bool()?
        }
        let mut frame = Frame::new(number);
        for v in &mut frame.pixels {
            *v = r.u32()?
        }
        if version >= 5 {
            m.spi.load(&mut r)?;
        }
        if version >= 6 {
            for card in &mut m.card {
                card.load(&mut r)?;
            }
        }
        // Older states leave the game's save as it is.
        m.backup = self.mem.backup.clone();
        if version >= 7 {
            m.infrared_passed = r.bool()?;
            m.backup.load(&mut r)?;
        }
        if version >= 8 {
            m.gx.load(&mut r)?;
            m.spi.load_chip(&mut r)?;
        }
        if version >= 9 {
            m.sound.load(&mut r)?;
        }
        if version >= 10 {
            m.rtc.load(&mut r)?;
            for i in 0..2 {
                m.waiting[i] = r.bool()?;
                m.busy[i] = r.u32()?;
            }
            m.gx.load_times(&mut r)?;
        }
        r.finish()?;
        m.refresh();
        m.resume_sound(version >= 9);
        m.sound.wanted = self.mem.sound.wanted;
        m.listened = self.mem.listened;
        self.cpu = cpu;
        self.mem = m;
        self.drawing.reset();
        self.frame = frame;
        Ok(())
    }
}
impl cheat::Memory for Bus<'_, usize> {
    fn read(&mut self, a: u32, bytes: u32) -> u32 {
        match bytes {
            1 => self.load8(a).into(),
            2 => self.load16(a).into(),
            _ => self.load32(a),
        }
    }
    fn write(&mut self, a: u32, bytes: u32, v: u32) {
        match bytes {
            1 => self.store8(a, v as u8),
            2 => self.store16(a, v as u16),
            _ => self.store32(a, v),
        }
    }
}

/// Frames for which "Close the lid" keeps it closed: long enough for a game to
/// go to sleep, and it opens again by itself.
pub const LID_FRAMES: u64 = 120;

pub struct Button;
impl Button {
    pub const A: u16 = 1 << 0;
    pub const B: u16 = 1 << 1;
    pub const SELECT: u16 = 1 << 2;
    pub const START: u16 = 1 << 3;
    pub const RIGHT: u16 = 1 << 4;
    pub const LEFT: u16 = 1 << 5;
    pub const UP: u16 = 1 << 6;
    pub const DOWN: u16 = 1 << 7;
    pub const R: u16 = 1 << 8;
    pub const L: u16 = 1 << 9;
    pub const X: u16 = 1 << 10;
    pub const Y: u16 = 1 << 11;
    /// Not buttons, but held like them: blowing into the microphone, and
    /// keeping the lid closed.
    pub const BLOW: u16 = 1 << 12;
    pub const LID: u16 = 1 << 13;
}
impl Console {
    pub fn set_touch(&mut self, p: Option<(u8, u8)>) {
        let r = &mut self.mem.io[1];
        r[310] = (r[310] & !64) | if p.is_none() { 64 } else { 0 };
        self.mem.touch = p;
    }
}

/// A game for tests: the first CPU counts at 0x02100000 for ever, and shows
/// the count as the backdrop of the top screen. The other one waits.
#[doc(hidden)]
pub fn counting_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    let code: [u32; 10] = [
        0xe3a0_0621, // r0 = 0x02100000
        0xe3a0_1405, // r1 = 0x05000000
        0xe3a0_2301, // r2 = 0x04000000
        0xe3a0_3801, // r3 = 0x10000
        0xe582_3000, // show the backdrop
        0xe590_4000, // r4 = [r0]
        0xe284_4001,
        0xe580_4000,
        0xe1c1_40b0, // [r1] = r4
        0xeaff_fffa, // again, from r4 = [r0]
    ];
    for (i, word) in code.iter().enumerate() {
        rom[0x4000 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
    }
    rom[0x5000..0x5004].copy_from_slice(&0xeaff_fffe_u32.to_le_bytes());
    let header: [(usize, u32); 8] = [
        (0x20, 0x4000),
        (0x24, 0x0200_0000),
        (0x28, 0x0200_0000),
        (0x2c, 40),
        (0x30, 0x5000),
        (0x34, 0x0380_0000),
        (0x38, 0x0380_0000),
        (0x3c, 4),
    ];
    for (at, v) in header {
        rom[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    rom
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(c: &mut Console) -> u32 {
        Bus(&mut c.mem, 0).load32(0x0210_0000)
    }

    #[test]
    fn sleep_stops_everything_until_the_lid_opens() {
        let mut c = Console::from_rom(counting_rom()).unwrap();
        c.set_capture(true);
        c.set_pad(Button::LID);
        c.run_frame();
        // The second CPU sleeps until the lid opens.
        let mut bus = Bus(&mut c.mem, 1);
        bus.store32(0x0400_0210, 1 << 22);
        bus.store8(0x0400_0301, 0xc0);
        let (before, tick) = (count(&mut c), c.mem.tick);
        c.drain_into(&mut vec![]);
        c.run_frame();
        assert_eq!((count(&mut c), c.mem.tick), (before, tick));
        assert_eq!(c.frame().number, 2);
        let mut silence = vec![];
        c.drain_into(&mut silence);
        assert!(silence.len() > 1000 && silence.iter().all(|&v| v == 0));
        // Also from a state.
        let state = c.save();
        c.load(&state).unwrap();
        c.run_frame();
        assert_eq!(count(&mut c), before);

        c.set_pad(0);
        c.run_frame();
        assert!(count(&mut c) > before && !c.mem.halted[1]);
        // A plain halt afterwards stops only the one CPU.
        c.mem.halted[1] = true;
        c.mem.io[1][0x216] = 0;
        let before = count(&mut c);
        c.run_frame();
        assert!(count(&mut c) > before);
    }

    #[test]
    fn a_reset_starts_again_with_the_save_and_the_cheats() {
        let mut c = Console::from_rom(counting_rom()).unwrap();
        c.load_backup(&[7; 512]).unwrap();
        c.set_cheats(vec![vec![(0x0210_0010, 0x63)]]);
        c.run_frame();
        assert!(count(&mut c) > 1000, "the program runs");
        c.reset().unwrap();
        assert_eq!((count(&mut c), c.frame().number), (0, 0));
        assert_eq!(c.backup(), [7; 512]);
        c.run_frame();
        assert_eq!(Bus(&mut c.mem, 0).load32(0x0210_0010), 0x63);
    }

    #[test]
    fn a_save_that_a_state_replaces_can_be_brought_back() {
        let dir = std::env::temp_dir().join(format!("ezds-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let aside = dir.join("game.sav.replaced");
        let mut c = Console::from_rom(counting_rom()).unwrap();
        assert!(c.swap_backup(&aside).is_err(), "nothing was replaced");
        c.change_backup(&[1; 512]);
        let old = c.save();
        // The same save, or a blank chip: nothing is lost.
        c.load_keeping(&old, &aside).unwrap();
        c.change_backup(&[0xff; 512]);
        c.load_keeping(&old, &aside).unwrap();
        assert!(!aside.exists());
        c.change_backup(&[2; 512]);
        c.load_keeping(&old, &aside).unwrap();
        assert_eq!(c.backup(), [1; 512]);
        // Loading it once more does not push the kept one out.
        c.load_keeping(&old, &aside).unwrap();
        c.run_frame();
        c.swap_backup(&aside).unwrap();
        assert_eq!((c.backup(), c.frame().number), (&[2; 512][..], 0));
        assert!(c.mem.backup.changed(), "it goes to the save file");
        c.swap_backup(&aside).unwrap();
        assert_eq!(c.backup(), [1; 512], "and back again");
        // Where it cannot be kept, the state is not loaded.
        c.change_backup(&[3; 512]);
        c.run_frame();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, b"").unwrap();
        let before = c.save();
        assert!(c.load_keeping(&old, &aside).is_err());
        assert!(c.save() == before);
        std::fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn cheats_see_the_buttons() {
        let mut c = Console::from_rom(counting_rom()).unwrap();
        // Only while Select is held, and only while X is.
        for (code, button) in [
            ((0x9400_0130, 0xfffb_0000), Button::SELECT),
            ((0x9400_0136, 0xfffe_0000), Button::X),
        ] {
            c.set_cheats(vec![vec![code, (0x0210_0010, 1)]]);
            for (pad, want) in [(0, 0), (button, 1)] {
                Bus(&mut c.mem, 0).store32(0x0210_0010, 0);
                c.set_pad(pad);
                c.run_frame();
                assert_eq!(Bus(&mut c.mem, 0).load32(0x0210_0010), want);
            }
        }
    }
}
