//! The clock chip, a Seiko S-35180 on three pins of the ARM7: data, clock and
//! select. While it is selected, bits move when the clock pin rises, and it
//! puts out its own when the pin falls: a command of eight, then the bytes
//! read or written, lowest bit first.
//!
//! The time runs on the emulated clock, so that a replay sees the same time.
//! Alarms are kept but never go off, and a game cannot set the date.
use crate::state::{Reader, Writer};

const DATA: u8 = 1;
const CLOCK: u8 = 2;
const SELECT: u8 = 4;
/// The game drives the data pin.
const DRIVEN: u8 = 16;
/// In the first status: 24 hours, not twice 12.
const HOURS_24: u8 = 2;

const TICKS: u64 = 33_513_982;
const DAY: u64 = 86_400;
/// The years 2000-2099, then it starts again.
const CENTURY: u64 = 36_525 * DAY;
/// 2000-01-01 in seconds since 1970.
const YEAR_2000: u64 = 946_684_800;
/// Until it is set: noon on 2026-01-01.
const START: u64 = 9_497 * DAY + DAY / 2;

pub struct Rtc {
    /// Seconds since 2000-01-01 at the tick `since`.
    seconds: u64,
    since: u64,
    pins: u8,
    /// The command under way, 0 before it is whole, and its bytes.
    command: u8,
    shift: u8,
    bits: u8,
    at: u8,
    bytes: [u8; 7],
    status: [u8; 2],
    /// Two alarms of three bytes, the adjustment and a free byte.
    kept: [u8; 8],
}

impl Default for Rtc {
    fn default() -> Self {
        Self {
            seconds: START,
            since: 0,
            pins: 0,
            command: 0,
            shift: 0,
            bits: 0,
            at: 0,
            bytes: [0; 7],
            status: [HOURS_24, 0],
            kept: [0; 8],
        }
    }
}

fn bcd(v: u64) -> u8 {
    (v / 10 * 16 + v % 10) as u8
}

fn days_in(year: u64, month: u64) -> u64 {
    match month {
        2 if year.is_multiple_of(4) => 29, // 2000 was a leap year
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Rtc {
    /// Set it to `now`, seconds since 1970 in local time.
    pub fn set(&mut self, now: u64, tick: u64) {
        self.seconds = now.saturating_sub(YEAR_2000) % CENTURY;
        self.since = tick;
    }

    /// Year, month, day, day of the week (0 is Sunday), hour, minute, second.
    fn date_time(&self, tick: u64) -> [u8; 7] {
        let now = (self.seconds + tick.saturating_sub(self.since) / TICKS) % CENTURY;
        let (mut days, time) = (now / DAY, now % DAY);
        let weekday = (days + 6) % 7; // 2000 began on a Saturday
        let (mut year, mut month) = (0, 1);
        while days >= 337 + days_in(year, 2) {
            days -= 337 + days_in(year, 2);
            year += 1;
        }
        while days >= days_in(year, month) {
            days -= days_in(year, month);
            month += 1;
        }
        let hour = time / 3600;
        let shown = if self.status[0] & HOURS_24 != 0 {
            hour
        } else {
            hour % 12
        };
        // The afternoon is marked either way.
        let hour = bcd(shown) | if hour >= 12 { 0x40 } else { 0 };
        let (minute, second) = (bcd(time / 60 % 60), bcd(time % 60));
        [
            bcd(year),
            bcd(month),
            bcd(days + 1),
            weekday as u8,
            hour,
            minute,
            second,
        ]
    }

    /// The game writes the pins. Returns what it then reads there.
    pub fn write(&mut self, v: u8, tick: u64) -> u8 {
        let old = std::mem::replace(&mut self.pins, v);
        if v & SELECT == 0 || old & SELECT == 0 {
            (self.command, self.shift, self.bits, self.at) = (0, 0, 0, 0);
        } else if v & !old & CLOCK != 0 && v & DRIVEN != 0 {
            self.shift |= (v & DATA) << self.bits;
            self.bits += 1;
            if self.bits == 8 {
                let byte = std::mem::take(&mut self.shift);
                self.bits = 0;
                self.take(byte, tick);
            }
        } else if old & !v & CLOCK != 0 && v & DRIVEN == 0 && self.command & 128 != 0 {
            let bit = self.bytes[usize::from(self.at)] >> self.bits & 1;
            self.pins = v & !DATA | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.bits = 0;
                self.at = (self.at + 1).min(6);
            }
        } else if v & DRIVEN == 0 {
            // The chip holds its bit.
            self.pins = v & !DATA | old & DATA;
        }
        self.pins
    }

    fn take(&mut self, byte: u8, tick: u64) {
        // The register's number arrives highest bit first.
        let register = |command: u8| usize::from((command >> 4 & 7).reverse_bits() >> 5);
        if self.command == 0 {
            // Commands can come from either end.
            let command = if byte & 0xf0 == 0x60 {
                byte.reverse_bits()
            } else {
                byte
            };
            if command & 15 != 6 {
                return;
            }
            self.command = command;
            self.bytes = [0; 7];
            let time = self.date_time(tick);
            match register(command) {
                n @ (0 | 1) => self.bytes[0] = self.status[n],
                2 => self.bytes = time,
                3 => self.bytes[..3].copy_from_slice(&time[4..]),
                n @ (4 | 5) => self.bytes[..3].copy_from_slice(&self.kept[(n - 4) * 3..][..3]),
                n => self.bytes[0] = self.kept[n],
            }
            return;
        }
        let at = usize::from(self.at);
        match register(self.command) {
            // The lowest bit resets the chip. The highest four are read-only.
            0 if byte & 1 != 0 => (self.status, self.kept) = ([0; 2], [0; 8]),
            0 => self.status[0] = byte & 14,
            1 => self.status[1] = byte,
            n @ (4 | 5) if at < 3 => self.kept[(n - 4) * 3 + at] = byte,
            n @ (6 | 7) => self.kept[n] = byte,
            _ => (),
        }
        self.at = (self.at + 1).min(6);
    }

    pub fn save(&self, w: &mut Writer) {
        w.u64(self.seconds);
        w.u64(self.since);
        w.bytes(&[self.pins, self.command, self.shift, self.bits, self.at]);
        w.bytes(&self.bytes);
        w.bytes(&self.status);
        w.bytes(&self.kept);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.seconds = r.u64()? % CENTURY;
        self.since = r.u64()?;
        self.pins = r.u8()?;
        self.command = r.u8()?;
        self.shift = r.u8()?;
        self.bits = r.u8()? & 7;
        self.at = r.u8()?.min(6);
        self.bytes.copy_from_slice(r.bytes(7)?);
        self.status.copy_from_slice(r.bytes(2)?);
        self.kept.copy_from_slice(r.bytes(8)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        arm7::ArmBus,
        machine::{Bus, Memory},
    };
    const PORT: u32 = 0x0400_0138;

    fn send(bus: &mut Bus, byte: u8) {
        for i in 0..8 {
            let bit = u16::from(byte >> i & 1);
            bus.write16(PORT, 0x74 | bit);
            bus.write16(PORT, 0x76 | bit);
        }
    }
    fn receive(bus: &mut Bus) -> u8 {
        (0..8).fold(0, |all, i| {
            bus.write16(PORT, 0x64);
            bus.write16(PORT, 0x66);
            all | (bus.read16(PORT) as u8 & 1) << i
        })
    }
    fn command(m: &mut Memory, command: u8) -> Bus<'_> {
        let mut bus = Bus(m, 1);
        bus.write16(PORT, 0x72);
        bus.write16(PORT, 0x76);
        // Highest bit first on the wire.
        send(&mut bus, command.reverse_bits());
        bus
    }

    #[test]
    fn it_tells_the_time_as_the_emulated_clock_runs() {
        let mut m = Memory::default();
        // 2024-02-28 23:59:58, a Wednesday.
        m.rtc.set(1_709_164_798, 0);
        let mut read = |tick, code, n| {
            m.tick = tick;
            let mut bus = command(&mut m, code);
            (0..n).map(|_| receive(&mut bus)).collect::<Vec<_>>()
        };
        let before = [0x24, 2, 0x28, 3, 0x63, 0x59, 0x58];
        assert_eq!(read(0, 0x65, 7), before);
        assert_eq!(read(3 * TICKS, 0x65, 7), [0x24, 2, 0x29, 4, 0, 0, 1]);
        assert_eq!(read(3 * TICKS, 0x67, 3), [0, 0, 1]);
        assert_eq!(read(0, 0x61, 1), [2]);
    }

    #[test]
    fn registers_are_kept_and_twelve_hours_work() {
        let mut m = Memory::default();
        send(&mut command(&mut m, 0x60), 0); // Twice 12 hours.
        assert_eq!(receive(&mut command(&mut m, 0x67)), 0x40, "noon");
        let mut bus = command(&mut m, 0x68);
        (1..=3).for_each(|v| send(&mut bus, v));
        let mut bus = command(&mut m, 0x69);
        assert_eq!([0; 3].map(|_| receive(&mut bus)), [1, 2, 3]);
    }
}
