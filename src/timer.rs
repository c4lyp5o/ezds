//! The four counters on each CPU share the bus clock.
use crate::machine::Memory;

/// Bus clocks to a step, as powers of two.
const SCALES: [u32; 4] = [0, 6, 8, 10];

impl Memory {
    /// Whether a counter runs at the full bus clock. The slower ones only
    /// move on every 64th tick.
    pub fn timers_run_fast(&self) -> bool {
        self.io.iter().any(|io| {
            (0..4).any(|i| {
                let control = io[0x102 + i * 4];
                control & 0x83 == 0x80 && (i == 0 || control & 4 == 0)
            })
        })
    }

    /// Rebuild what is worked out from the registers.
    pub fn refresh(&mut self) {
        self.map_tcm();
        self.fast_timers = self.timers_run_fast();
        self.maps = crate::vram::Map::all(&self.io[0][..]);
        self.redraw |= crate::drawing::MAPS;
    }

    /// The first tick after this one at which a timer may run over, or an
    /// earlier one.
    pub fn next_timer_tick(&self) -> u64 {
        let mut next = (self.tick | 63) + 1;
        if self.fast_timers {
            for (io, timers) in self.io.iter().zip(&self.timers) {
                for (timer, &count) in timers.iter().enumerate() {
                    let control = io[0x102 + timer * 4];
                    if control & 128 != 0 && (timer == 0 || control & 4 == 0) {
                        let scale = SCALES[usize::from(control & 3)];
                        let end = (self.tick >> scale) + 0x10000 - u64::from(count);
                        next = next.min(end << scale);
                    }
                }
            }
        }
        next
    }

    /// Move the timers on from the tick `from` to the current one.
    #[inline]
    pub fn run_timers(&mut self, from: u64) {
        if self.fast_timers || from >> 6 != self.tick >> 6 {
            self.advance_timers(from);
        }
    }

    fn advance_timers(&mut self, from: u64) {
        for (io, timers) in self.io.iter_mut().zip(&mut self.timers) {
            // How often the timer before ran over.
            let mut carried = 0;
            for (timer, counter) in timers.iter_mut().enumerate() {
                let at = 0x100 + timer * 4;
                let control = io[at + 2];
                let steps = if timer != 0 && control & 4 != 0 {
                    carried
                } else {
                    let scale = SCALES[usize::from(control & 3)];
                    (self.tick >> scale) - (from >> scale)
                };
                carried = 0;
                if control & 128 == 0 {
                    continue;
                }
                let count = u64::from(*counter) + steps;
                *counter = count as u16;
                if count > 0xffff {
                    let reload = u16::from_le_bytes([io[at], io[at + 1]]);
                    let period = 0x10000 - u64::from(reload);
                    let past = count - 0x10000;
                    *counter = reload + (past % period) as u16;
                    carried = 1 + past / period;
                    if control & 64 != 0 {
                        io[0x214] |= 8 << timer;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{arm7::ArmBus, machine::Bus};

    #[test]
    fn overflow_reloads_and_clocks_next_timer() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write32(0x04000100, 0x00c0_fffe);
        bus.write32(0x04000104, 0x00c4_ffff);
        m.tick = 1;
        m.run_timers(0);
        assert_eq!(m.next_timer_tick(), 2);
        assert_eq!(m.timers[0][0], 0xffff);
        assert_eq!(m.io[0][0x214], 0);
        m.tick = 2;
        m.run_timers(1);
        assert_eq!(m.timers[0][..2], [0xfffe, 0xffff]);
        assert_eq!(m.io[0][0x214], 0x18);
    }

    #[test]
    fn many_ticks_at_once_are_the_same_as_one_by_one() {
        let [one, all] = [1, 997].map(|stride| {
            let mut m = Memory::default();
            let mut bus = Bus(&mut m, 1);
            for (i, v) in [0x00c0_fff9, 0x00c4_fffd, 0x00c1_ff00, 0x0084_0000]
                .into_iter()
                .enumerate()
            {
                bus.write32(0x04000100 + i as u32 * 4, v);
            }
            while m.tick < 997 * 60 {
                m.tick += stride;
                m.run_timers(m.tick - stride);
            }
            (m.timers, m.io[1][0x214])
        });
        assert_eq!(one, all);
    }
}
