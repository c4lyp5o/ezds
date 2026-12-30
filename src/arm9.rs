//! ARM946E-S instructions added to the ARM7 decoder.
use crate::arm7::{Arm7, ArmBus};
impl Arm7 {
    pub(crate) fn exchange_v5(&mut self, target: u32) {
        self.cpsr = (self.cpsr & !crate::arm7::T) | ((target & 1) << 5);
        self.branch(target & if target & 1 == 0 { !3 } else { !1 });
    }

    /// BLX in Thumb code: to a register, and the second half of a long one.
    #[inline(always)]
    pub(crate) fn thumb_v5(&mut self, instr: u32) -> bool {
        let target = if instr & 0xff87 == 0x4780 {
            self.reg((instr >> 3 & 15) as usize)
        } else if instr & 0xf801 == 0xe800 {
            self.r[14].wrapping_add((instr & 0x7ff) << 1) & !3
        } else {
            return false;
        };
        self.r[14] = self.r[15] | 1;
        self.exchange_v5(target);
        true
    }

    #[inline(always)]
    pub(crate) fn v5(&mut self, bus: &mut impl ArmBus, i: u32) -> bool {
        let d = (i >> 12 & 15) as usize;
        let m = self.reg((i & 15) as usize);
        if i & 0xfff_fff0 == 0x12f_ff30 {
            self.r[14] = self.r[15];
            self.exchange_v5(m);
        } else if i & 0xfff_0ff0 == 0x16f_0f10 {
            self.r[d] = m.leading_zeros();
        } else if i & 0xf00_0f10 == 0xe00_0f10 {
            let v = bus.cp15(i, self.reg(d));
            if i & 0x100000 != 0 {
                if d == 15 {
                    self.cpsr = (self.cpsr & 0x0fff_ffff) | (v & 0xf000_0000);
                } else {
                    self.r[d] = v;
                }
            }
        } else if i & 0xf90_0ff0 == 0x100_0050 {
            let n = self.r[(i >> 16 & 15) as usize] as i32;
            let factor = if i & 0x400000 != 0 { 2 } else { 1 };
            let b = n.saturating_mul(factor);
            let a = m as i32;
            let result = if i & 0x200000 == 0 {
                a.checked_add(b)
            } else {
                a.checked_sub(b)
            };
            if result.is_none() || n.checked_mul(factor).is_none() {
                self.cpsr |= 1 << 27
            }
            self.r[d] = result.unwrap_or(if a < 0 { i32::MIN } else { i32::MAX }) as u32;
        } else if i & 0xf90_0090 == 0x100_0080 {
            self.signed_multiply(i);
        } else if i & 0xe10_00d0 == 0x000_00d0 {
            self.doubleword(bus, i, d, m);
        } else {
            return false;
        }
        true
    }

    fn signed_multiply(&mut self, i: u32) {
        let top = (i >> 16 & 15) as usize;
        let low = (i >> 12 & 15) as usize;
        let lhs = self.r[(i & 15) as usize] as i32;
        let rhs = self.r[(i >> 8 & 15) as usize] as i32;
        let x = i & 32 != 0;
        let half = |value: i32, upper: bool| (value >> (u32::from(upper) * 16)) as i16 as i32;
        let rhs = half(rhs, i & 64 != 0);
        let pair = half(lhs, x) * rhs;
        let word = ((i64::from(lhs) * i64::from(rhs)) >> 16) as i32;
        let (value, overflow) = match i >> 21 & 3 {
            0 => pair.overflowing_add(self.r[low] as i32),
            1 if !x => word.overflowing_add(self.r[low] as i32),
            1 => (word, false),
            2 => {
                let acc = (u64::from(self.r[top]) << 32) | u64::from(self.r[low]);
                let result = acc.wrapping_add(pair as i64 as u64);
                self.r[low] = result as u32;
                self.r[top] = (result >> 32) as u32;
                return;
            }
            _ => (pair, false),
        };
        self.r[top] = value as u32;
        if overflow {
            self.cpsr |= 1 << 27;
        }
    }

    fn doubleword(&mut self, bus: &mut impl ArmBus, i: u32, dest: usize, offset_reg: u32) {
        if dest >= 14 || dest & 1 != 0 {
            return;
        }
        let base_reg = (i >> 16 & 15) as usize;
        let base = self.reg(base_reg);
        let offset = if i & (1 << 22) != 0 {
            ((i >> 4) & 0xf0) | (i & 15)
        } else {
            offset_reg
        };
        let adjusted = if i & (1 << 23) != 0 {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let pre = i & (1 << 24) != 0;
        let addr = if pre { adjusted } else { base } & !3;
        if (!pre || i & (1 << 21) != 0) && base_reg != 15 {
            self.r[base_reg] = adjusted;
        }
        if i & 32 == 0 {
            self.r[dest] = bus.read32(addr);
            self.r[dest + 1] = bus.read32_next(addr.wrapping_add(4));
        } else {
            bus.write32(addr, self.r[dest]);
            bus.write32_next(addr.wrapping_add(4), self.r[dest + 1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Bus, Memory};

    #[test]
    fn thumb_blx_returns_to_thumb_through_link_register() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 0);
        let base = 0x02000000;
        bus.write16(base, 0xf000); // BL prefix
        bus.write16(base + 2, 0xe802); // BLX to base + 8
        bus.write32(base + 8, 0xe12fff1e); // BX lr
        let mut cpu = Arm7::new();
        cpu.exchange_v5(base | 1);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.r[15], base + 8);
        assert!(!cpu.thumb());
        cpu.step(&mut bus);
        assert_eq!(cpu.r[15], base + 4);
        assert!(cpu.thumb());
    }

    #[test]
    fn pop_pc_interworks_on_arm9_only() {
        let mut memory = Memory::default();
        let base = 0x02000000;
        Bus(&mut memory, 0).write16(base, 0xbd00);
        Bus(&mut memory, 0).write32(base + 16, base + 8);
        for i in 0..2 {
            let mut cpu = Arm7::new();
            cpu.exchange_v5(base | 1);
            cpu.r[13] = base + 16;
            cpu.step(&mut Bus(&mut memory, i));
            assert_eq!(cpu.r[15], base + 8);
            assert_eq!(cpu.thumb(), i == 1);
        }
    }

    #[test]
    fn arm9_doubleword_and_signed_multiply() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 0);
        let base = 0x02000000;
        for (i, insn) in [0xe1c200f8, 0xe1c240d8, 0xe1630180].into_iter().enumerate() {
            bus.write32(base + 4 * i as u32, insn);
        }
        let mut cpu = Arm7::new();
        cpu.branch(base);
        cpu.r[0] = 0x0000fffe;
        cpu.r[1] = 3;
        cpu.r[2] = base + 32;
        for _ in 0..3 {
            cpu.step(&mut bus);
        }
        assert_eq!(&cpu.r[4..6], &[0x0000fffe, 3]);
        assert_eq!(cpu.r[3], (-6_i32) as u32);
    }
}
