//! ARM9 divide and square-root unit. Results are ready as soon as an input
//! changes, so the busy bits always read clear.
use crate::machine::Memory;

const DIV: usize = 0x280;
const SQRT: usize = 0x2b0;

impl Memory {
    pub fn write_math(&mut self, at: usize, v: u8) {
        let io = &mut self.io[0];
        match at {
            0x280 | 0x2b0 => io[at] = v & 3,
            0x290..=0x29f | 0x2b8..=0x2bf => io[at] = v,
            // The results and the status bits are read-only.
            _ => return,
        }
        if at < SQRT {
            divide(&mut io[..])
        } else {
            root(&mut io[..])
        }
    }
}

fn wide(io: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(io[at..at + 8].try_into().unwrap())
}

fn divide(io: &mut [u8]) {
    let (numer, denom) = (wide(io, DIV + 0x10) as i64, wide(io, DIV + 0x18) as i64);
    let mode = io[DIV];
    let n = if mode == 0 {
        i64::from(numer as i32)
    } else {
        numer
    };
    let d = if mode == 2 {
        denom
    } else {
        i64::from(denom as i32)
    };
    let (quotient, remainder) = if d == 0 {
        let q: i64 = if n < 0 { 1 } else { -1 };
        // In 32-bit mode the upper half has the opposite sign extension.
        (if mode == 0 { q ^ (-1 << 32) } else { q }, n)
    } else if mode == 0 && n == i64::from(i32::MIN) && d == -1 {
        (1 << 31, 0)
    } else {
        (n.wrapping_div(d), n.wrapping_rem(d))
    };
    // The flag tests all 64 bits, whichever width the mode divides by.
    io[DIV + 1] = u8::from(denom == 0) << 6;
    io[DIV + 0x20..DIV + 0x28].copy_from_slice(&quotient.to_le_bytes());
    io[DIV + 0x28..DIV + 0x30].copy_from_slice(&remainder.to_le_bytes());
}

fn root(io: &mut [u8]) {
    let input = wide(io, SQRT + 8);
    let value = if io[SQRT] & 1 == 0 {
        input & 0xffff_ffff
    } else {
        input
    };
    io[SQRT + 4..SQRT + 8].copy_from_slice(&(value.isqrt() as u32).to_le_bytes());
}

#[cfg(test)]
mod tests {
    use crate::{
        arm7::ArmBus,
        machine::{Bus, Memory},
    };

    fn put(bus: &mut Bus, at: u32, v: u64) {
        bus.write32(at, v as u32);
        bus.write32(at + 4, (v >> 32) as u32);
    }
    fn get(bus: &mut Bus, at: u32) -> i64 {
        (u64::from(bus.read32(at)) | u64::from(bus.read32(at + 4)) << 32) as i64
    }

    #[test]
    fn division_modes_and_edge_cases() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        let min = i64::from(i32::MIN);
        let cases: [(u16, i64, i64, i64, i64); 9] = [
            (0, -7, 2, -3, -1),
            (0, min, -1, 1 << 31, 0),
            (0, 5, 0, 0xffff_ffff, 5),
            (0, -5, 0, 1 - (1 << 32), -5),
            // A fade step: 1.0 / 40.0 with 32 fraction bits.
            (1, 0x1000 << 32, 40 << 12, 0x0666_6666, 0x10000),
            (1, 9, 1 << 32, -1, 9),
            (2, 9 << 32, 2 << 32, 4, 1 << 32),
            (2, i64::MIN, -1, i64::MIN, 0),
            (2, -9, 0, 1, -9),
        ];
        for (mode, n, d, quotient, remainder) in cases {
            bus.write16(0x0400_0280, mode);
            put(&mut bus, 0x0400_0290, n as u64);
            put(&mut bus, 0x0400_0298, d as u64);
            assert_eq!(get(&mut bus, 0x0400_02a0), quotient, "{mode}: {n} / {d}");
            assert_eq!(get(&mut bus, 0x0400_02a8), remainder, "{mode}: {n} % {d}");
            let zero = if d == 0 { 0x4000 } else { 0 };
            assert_eq!(bus.read16(0x0400_0280), mode | zero);
        }
        bus.write32(0x0400_02a0, 77);
        assert_eq!(get(&mut bus, 0x0400_02a0), 1);
    }

    #[test]
    fn square_root_uses_the_selected_width() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        put(&mut bus, 0x0400_02b8, (1 << 40) + 99);
        assert_eq!(bus.read32(0x0400_02b4), 9);
        bus.write16(0x0400_02b0, 1);
        assert_eq!(bus.read32(0x0400_02b4), 1 << 20);
        put(&mut bus, 0x0400_02b8, u64::MAX);
        assert_eq!(bus.read32(0x0400_02b4), u32::MAX);
        assert_eq!(bus.read16(0x0400_02b0), 1);
    }
}
