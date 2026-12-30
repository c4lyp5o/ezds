//! DS arithmetic, memory copy and unpacking services.
use crate::arm7::ArmBus;
pub fn call(bus: &mut impl ArmBus, n: u32, r: &mut [u32; 16]) -> bool {
    let (a, b, k) = (r[0], r[1], r[2]);
    match n {
        9 => {
            let (x, y) = (a as i32, b as i32);
            let q = if y == 0 {
                if x < 0 { 1 } else { -1 }
            } else {
                x.wrapping_div(y)
            };
            r[0] = q as u32;
            r[1] = if y == 0 { a } else { x.wrapping_rem(y) as u32 };
            r[3] = q.unsigned_abs()
        }
        11 | 12 => copy(
            bus,
            a,
            b,
            k & 0x1fffff,
            n == 12 || k & 0x4000000 != 0,
            k & 0x1000000 != 0,
        ),
        13 => r[0] = a.isqrt(),
        14 => {
            let mut crc = a as u16;
            // The BIOS reads halfwords, low byte first.
            for offset in 0..(k & !1).min(16 << 20) {
                crc = crc16_byte(crc, bus.read8((b & !1).wrapping_add(offset)));
            }
            r[0] = u32::from(crc);
        }
        17 | 20 => {
            let size = bus.read32(a) >> 8;
            let mut src = a.wrapping_add(3);
            let next = || {
                src = src.wrapping_add(1);
                bus.read8(src)
            };
            let bytes = if n == 17 {
                lz77(next, size)
            } else {
                run_length(next, size)
            };
            for (i, v) in bytes.into_iter().enumerate() {
                bus.write8(b.wrapping_add(i as u32), v)
            }
        }
        15 => r[0] = 0, // Not a debugger.
        16 => bit_unpack(bus, a, b, k),
        18 | 19 | 21 => r[0] = unpack_by_callback(bus, n, r),
        22 | 24 if bus.arm9() => unfilter(bus, a, b, n == 24),
        26 => r[0] = sine(a),
        27 => r[0] = pitch(a),
        28 => r[0] = volume(a),
        31 if bus.arm9() => bus.write8(0x0400_0300, a as u8),
        _ => return false,
    }
    true
}

/// A quarter sine wave in 64 steps, for the ARM7 sound driver.
fn sine(step: u32) -> u32 {
    let angle = f64::from(step & 63) * std::f64::consts::PI / 128.0;
    (32767.0 * angle.sin()).round() as u32
}

/// The fraction of an octave, in 768 steps, as a timer scale above 1.0.
fn pitch(step: u32) -> u32 {
    let octave = f64::from(step.min(767)) / 768.0;
    (65536.0 * (octave.exp2() - 1.0)).round() as u32
}

/// Tenths of a decibel to a channel volume. Quiet steps are scaled up to
/// match the hardware divider that the sound driver selects for them.
fn volume(step: u32) -> u32 {
    let step = step.min(723);
    // The last step before each change of scale is one below full.
    if matches!(step, 602 | 662 | 722) {
        return 126;
    }
    let scale = match step {
        0..=482 => 2048.0,
        483..=602 => 512.0,
        603..=662 => 256.0,
        _ => 128.0,
    };
    let level = scale * 10f64.powf((f64::from(step) - 723.0) / 200.0);
    level.round().min(127.0) as u32
}
fn copy(bus: &mut impl ArmBus, src: u32, dst: u32, count: u32, words: bool, fill: bool) {
    let size = if words { 4 } else { 2 };
    let (mut src, mut dst) = (src & !(size - 1), dst & !(size - 1));
    for _ in 0..count {
        if words {
            let v = bus.read32(src);
            bus.write32(dst, v);
        } else {
            let v = bus.read16(src);
            bus.write16(dst, v);
        }
        if !fill {
            src = src.wrapping_add(size);
        }
        dst = dst.wrapping_add(size);
    }
}
fn lz77(mut next: impl FnMut() -> u8, size: u32) -> Vec<u8> {
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let kinds = next();
        for bit in (0..8).rev() {
            if kinds >> bit & 1 == 0 {
                out.push(next());
            } else {
                // A piece of what came before, perhaps of itself.
                let (a, b) = (usize::from(next()), usize::from(next()));
                let back = (a & 15) << 8 | b;
                for _ in 0..(a >> 4) + 3 {
                    let v = out.len().checked_sub(back + 1).map_or(0, |at| out[at]);
                    out.push(v);
                }
            }
        }
    }
    out.truncate(size);
    out
}

fn run_length(mut next: impl FnMut() -> u8, size: u32) -> Vec<u8> {
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let head = next();
        if head & 0x80 != 0 {
            let v = next();
            out.resize(out.len() + usize::from(head & 0x7f) + 3, v);
        } else {
            for _ in 0..=head {
                out.push(next());
            }
        }
    }
    out.truncate(size);
    out
}

/// Widen packed values, adding an offset to all or to those that are not 0.
fn bit_unpack(bus: &mut impl ArmBus, src: u32, mut dst: u32, info: u32) {
    let length = u32::from(bus.read16(info));
    let from = u32::from(bus.read8(info.wrapping_add(2)));
    let to = u32::from(bus.read8(info.wrapping_add(3)));
    let offset = bus.read32(info.wrapping_add(4));
    if !matches!(from, 1 | 2 | 4 | 8) || !matches!(to, 1 | 2 | 4 | 8 | 16 | 32) {
        return;
    }
    let (mut word, mut filled) = (0, 0);
    for i in 0..length {
        let byte = u32::from(bus.read8(src.wrapping_add(i)));
        for bit in (0..8).step_by(from as usize) {
            let mut v = byte >> bit & ((1 << from) - 1);
            if v != 0 || offset >> 31 != 0 {
                v = v.wrapping_add(offset & 0x7fff_ffff);
            }
            word |= v << filled;
            filled += to;
            if filled == 32 {
                bus.write32(dst, word);
                dst = dst.wrapping_add(4);
                (word, filled) = (0, 0);
            }
        }
    }
}

/// Undo a filter that stored each value as the difference to the last.
fn unfilter(bus: &mut impl ArmBus, src: u32, dst: u32, wide: bool) {
    let size = bus.read32(src) >> 8;
    let src = src.wrapping_add(4);
    let mut sum = 0u16;
    if wide {
        for i in (0..size).step_by(2) {
            sum = sum.wrapping_add(bus.read16(src.wrapping_add(i)));
            bus.write16(dst.wrapping_add(i), sum);
        }
    } else {
        for i in 0..size {
            sum = sum.wrapping_add(u16::from(bus.read8(src.wrapping_add(i))));
            bus.write8(dst.wrapping_add(i), sum as u8);
        }
    }
}

/// Where a program's callback returns to.
const CALLBACK_RETURN: u32 = 0xffff_ffe0;

/// Run a function of the program with `source` in r0. `None` if it does not
/// come back.
#[cold]
#[inline(never)]
fn call_back(bus: &mut impl ArmBus, r: &[u32; 16], target: u32, source: u32) -> Option<u32> {
    let mut cpu = Arm7::new();
    cpu.write_cpsr(MODE_SYS);
    cpu.r = *r;
    cpu.r[0] = source;
    cpu.r[14] = CALLBACK_RETURN;
    cpu.exchange_v5(target);
    for _ in 0..100_000 {
        cpu.step(bus);
        if cpu.r[15] == CALLBACK_RETURN {
            return Some(cpu.r[0]);
        }
    }
    None
}

/// Unpack data that the program reads itself, by functions listed at r3: open
/// (gives the header), close (may be missing), and get 8, 16 or 32 bits. The
/// result goes to memory that takes no single bytes. Returns the size, or the
/// program's error.
fn unpack_by_callback(bus: &mut impl ArmBus, kind: u32, r: &[u32; 16]) -> u32 {
    let calls: [u32; 5] = std::array::from_fn(|i| bus.read32(r[3].wrapping_add(i as u32 * 4)));
    let mut at = r[0];
    let mut stuck = false;
    let mut get = |bus: &mut _, call: usize, size: u32| {
        if stuck {
            return 0;
        }
        let v = call_back(bus, r, calls[call], at);
        at = at.wrapping_add(size);
        stuck = v.is_none();
        v.unwrap_or(0)
    };
    let header = get(bus, 0, 4);
    if (header as i32) < 0 {
        return header;
    }
    let size = header >> 8;
    let out = match kind {
        18 => lz77(|| get(bus, 2, 1) as u8, size),
        21 => run_length(|| get(bus, 2, 1) as u8, size),
        _ => {
            let length = get(bus, 2, 1) as u8;
            let tree: Vec<u8> = std::iter::once(length)
                .chain((0..usize::from(length) * 2 + 1).map(|_| get(bus, 2, 1) as u8))
                .collect();
            huffman(|| get(bus, 4, 4), &tree, header & 15, size)
        }
    };
    let unit = if kind == 19 { 4 } else { 2 };
    for (i, part) in out.chunks(unit).enumerate() {
        let to = r[1].wrapping_add((i * unit) as u32);
        let mut bytes = [0; 4];
        bytes[..part.len()].copy_from_slice(part);
        let word = u32::from_le_bytes(bytes);
        if unit == 4 {
            bus.write32(to, word);
        } else {
            bus.write16(to, word as u16);
        }
    }
    if calls[1] != 0 {
        let closed = get(bus, 1, 0);
        if (closed as i32) < 0 {
            return closed;
        }
    }
    size
}

/// `tree` begins with its length byte. Values have 4 or 8 bits, low part first.
fn huffman(mut next: impl FnMut() -> u32, tree: &[u8], bits: u32, size: u32) -> Vec<u8> {
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    let mut node = 1;
    let mut half = None;
    while out.len() < size && matches!(bits, 4 | 8) {
        let word = next();
        for bit in (0..32).rev() {
            let side = word >> bit & 1;
            let branch = tree.get(node).copied().unwrap_or(0);
            node = (node & !1) + usize::from(branch & 63) * 2 + 2 + side as usize;
            // Bits 7 and 6 say that the child for 0 and 1 is a value.
            if branch << side & 128 == 0 {
                continue;
            }
            let v = tree.get(node).copied().unwrap_or(0);
            node = 1;
            if bits == 8 {
                out.push(v);
            } else if let Some(low) = half.take() {
                out.push(low | v << 4);
            } else {
                half = Some(v & 15);
            }
        }
    }
    out.truncate(size);
    out
}

use crate::{
    arm7::{Arm7, I, MODE_IRQ, MODE_SYS},
    machine::{Bus, Cpu},
};

const IRQ_RETURN: u32 = 0xffff_fff0;
const IRQ_SAVED: [usize; 6] = [0, 1, 2, 3, 12, 14];

/// Enter the handler installed by the program through the BIOS IRQ ABI.
pub fn enter_irq<C: Cpu>(cpu: &mut Arm7, bus: &mut Bus<'_, C>) {
    if cpu.cpsr & I != 0 {
        return;
    }
    let vector = if bus.1.index() == 0 {
        (bus.0.cp[9] & 0xffff_c000) + 0x3ffc
    } else {
        0x0380_fffc
    };
    let target = bus.read32(vector);
    cpu.irq();
    if target == 0 {
        return;
    }
    let sp = cpu.r[13].wrapping_sub(24);
    cpu.r[13] = sp;
    for (i, reg) in IRQ_SAVED.into_iter().enumerate() {
        bus.write32(sp.wrapping_add(4 * i as u32), cpu.r[reg]);
    }
    cpu.r[0] = 0x0400_0000;
    cpu.r[14] = IRQ_RETURN;
    cpu.branch(target & !3);
}

#[inline]
pub fn leave_irq<C: Cpu>(cpu: &mut Arm7, bus: &mut Bus<'_, C>) {
    if cpu.r[15] != IRQ_RETURN || cpu.mode() != MODE_IRQ {
        return;
    }
    let sp = cpu.r[13];
    for (i, reg) in IRQ_SAVED.into_iter().enumerate() {
        cpu.r[reg] = bus.read32(sp.wrapping_add(4 * i as u32));
    }
    cpu.r[13] = sp.wrapping_add(24);
    let pc = cpu.r[14].wrapping_sub(4);
    cpu.write_cpsr(cpu.get_spsr());
    cpu.branch(pc);
}

pub(crate) fn crc16_byte(mut crc: u16, value: u8) -> u16 {
    crc ^= u16::from(value);
    for _ in 0..8 {
        crc = (crc >> 1) ^ if crc & 1 != 0 { 0xa001 } else { 0 };
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{arm7::T, machine::Memory};

    #[test]
    fn irq_preserves_registers_and_returns_to_thumb() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 1);
        bus.write32(0x0380_fffc, 0x0380_1000);
        bus.write32(0x0380_1000, 0xe3a0_0000); // MOV r0, #0
        bus.write32(0x0380_1004, 0xe12f_ff1e); // BX lr
        let mut cpu = Arm7::new();
        cpu.r_irq[0] = 0x0380_ff80;
        cpu.write_cpsr(MODE_SYS | T);
        cpu.branch(0x0200_0100);
        cpu.r[0] = 42;
        enter_irq(&mut cpu, &mut bus);
        assert_eq!(cpu.mode(), MODE_IRQ);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        leave_irq(&mut cpu, &mut bus);
        assert_eq!(cpu.cpsr, MODE_SYS | T);
        assert_eq!(cpu.r[15], 0x0200_0100);
        assert_eq!(cpu.r[0], 42);
    }

    /// Main memory with `data` at its start and, at 0x800, functions that read
    /// it, with their list at 0x900.
    fn with_callbacks(data: &[u8]) -> Memory {
        let mut m = Memory::default();
        m.ram[..data.len()].copy_from_slice(data);
        let code: [u32; 7] = [
            0xe590_0000, // open and get 32 bits: ldr r0, [r0]
            0xe12f_ff1e, // bx lr
            0x4770_7800, // get 8 bits, in Thumb: ldrb r0, [r0]; bx lr
            0,
            0,
            0,
            0,
        ];
        let base = 0x0200_0800;
        for (i, v) in code.into_iter().enumerate() {
            Bus(&mut m, 0).write32(base + i as u32 * 4, v);
        }
        for (i, v) in [base, 0, base + 9, 0, base].into_iter().enumerate() {
            Bus(&mut m, 0).write32(0x0200_0900 + i as u32 * 4, v);
        }
        m
    }

    fn unpacked(cpu: usize, n: u32, data: &[u8], size: usize) -> Vec<u8> {
        let mut m = with_callbacks(data);
        let mut r = [0; 16];
        (r[0], r[1], r[2]) = (0x0200_0000, 0x0200_1000, 0x0200_0700);
        r[3] = 0x0200_0900;
        r[13] = 0x0200_2000;
        assert!(call(&mut Bus(&mut m, cpu), n, &mut r));
        m.ram[0x1000..0x1000 + size].to_vec()
    }

    #[test]
    fn data_is_unpacked_through_the_programs_own_functions() {
        for cpu in 0..2 {
            let lz = [0x10, 6, 0, 0, 0x20, b'a', b'b', 0x10, 1];
            assert_eq!(unpacked(cpu, 18, &lz, 8), b"ababab\0\0");
            let rl = [0x30, 5, 0, 0, 0x80, 7, 1, 8, 9];
            assert_eq!(unpacked(cpu, 21, &rl, 5), [7, 7, 7, 8, 9]);
            // 0 is A; 10 is B and 11 is C. "ABCA" is 0 10 11 0.
            // The tree is filled up to eight bytes, a whole number of words.
            let data = [
                0x28, 4, 0, 0, 3, 0x80, b'A', 0xc0, b'B', b'C', 0, 0, 0, 0, 0, 0x58,
            ];
            assert_eq!(unpacked(cpu, 19, &data, 4), b"ABCA");
        }
    }

    #[test]
    fn filters_and_packed_bits() {
        assert_eq!(
            unpacked(0, 22, &[0x81, 4, 0, 0, 5, 1, 255, 2], 4),
            [5, 6, 5, 7]
        );
        let wide = [0x82, 4, 0, 0, 0xff, 0, 1, 0];
        assert_eq!(unpacked(0, 24, &wide, 4), [0xff, 0, 0, 1]);
        let mut data = [0; 0x708];
        data[0] = 0b1001;
        // One byte, 1 bit to 4, plus 2 where not 0.
        data[0x700..].copy_from_slice(&[1, 0, 1, 4, 2, 0, 0, 0]);
        assert_eq!(unpacked(1, 16, &data, 4), [3, 0x30, 0, 0]);
    }

    #[test]
    fn waiting_ends_with_the_interrupt_that_was_asked_for() {
        for i in 0..2 {
            let mut m = Memory::default();
            m.cp[1] = 1 << 16;
            m.cp[9] = 0x0280_0000;
            m.map_tcm();
            let reports = [0x0280_3ff8, 0x0380_fff8][i];
            let mut r = [0; 16];
            let mut bus = Bus(&mut m, i);
            bus.write32(reports, 1);
            assert!(bus.swi(5, &mut r));
            assert!(bus.swi_again() && bus.0.halted[i], "an old report");
            // Another interrupt wakes it, and it sleeps again.
            bus.0.halted[i] = false;
            bus.write32(reports, 8);
            bus.swi(5, &mut r);
            assert!(bus.swi_again() && bus.0.halted[i]);
            bus.0.halted[i] = false;
            bus.write32(reports, 9);
            bus.swi(5, &mut r);
            assert!(!bus.swi_again() && !bus.0.halted[i]);
            assert_eq!(bus.read32(reports), 8);
            // An old report will do when r0 is 0.
            (r[0], r[1]) = (0, 8);
            bus.swi(4, &mut r);
            assert!(!bus.swi_again());
        }
    }

    #[test]
    fn crc16_processes_halfwords_low_byte_first() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 0);
        let base = 0x0200_0000;
        for (offset, byte) in b"12345678".iter().copied().enumerate() {
            bus.write8(base + offset as u32, byte);
        }
        let mut regs = [0; 16];
        regs[..3].copy_from_slice(&[0xffff, base, 8]);
        assert!(call(&mut bus, 14, &mut regs));
        assert_eq!(regs[0], 0x37dd);
    }

    #[test]
    fn sound_tables_match_known_entries_and_return_to_the_caller() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 1);
        let base = 0x0380_1000;
        for (call, input, expected) in [
            (0x1a, 0, 0),
            (0x1a, 3, 2410),
            (0x1a, 63, 0x7ff5),
            (0x1b, 0, 0),
            (0x1b, 3, 178),
            (0x1b, 767, 0xff8a),
            (0x1c, 0, 0),
            (0x1c, 1, 1),
            (0x1c, 96, 2),
            (0x1c, 482, 127),
            (0x1c, 602, 126),
            (0x1c, 723, 127),
        ] {
            bus.write16(base, 0xdf00 | call);
            let mut cpu = Arm7::new();
            cpu.write_cpsr(MODE_SYS | T);
            cpu.branch(base);
            cpu.r[0] = input;
            cpu.step(&mut bus);
            assert_eq!(cpu.r[0], expected, "call {call:#x}, input {input}");
            assert_eq!(cpu.r[15], base + 2);
            assert_eq!(cpu.cpsr, MODE_SYS | T);
        }
    }

    #[test]
    fn wait_by_loop_uses_cpu_clock_ratio() {
        let mut memory = Memory {
            tick: 100,
            ..Memory::default()
        };
        for i in 0..2 {
            let mut regs = [8; 16];
            assert!(Bus(&mut memory, i).swi(3, &mut regs));
            assert_eq!(regs[0], 0);
        }
        assert_eq!(memory.delay_until, [116, 132]);
    }
}
