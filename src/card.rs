//! The normal DS game-card data port.
use crate::{
    machine::Memory,
    state::{Reader, Writer},
};

#[derive(Default)]
pub struct Transfer {
    address: u32,
    remaining: u32,
    kind: u8,
}

impl Transfer {
    pub fn ready(&self) -> bool {
        self.remaining != 0
    }

    pub fn save(&self, w: &mut Writer) {
        w.u32(self.address);
        w.u32(self.remaining);
        w.u8(self.kind);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.address = r.u32()?;
        self.remaining = r.u32()?;
        self.kind = r.u8()?;
        if self.remaining > 0x4000 || self.remaining & 3 != 0 || self.kind > 3 {
            return Err("invalid game-card transfer".into());
        }
        Ok(())
    }
}

impl Memory {
    pub fn start_card(&mut self, cpu: usize) {
        // The two CPUs share the card. EXMEMCNT picks the owner.
        if cpu != usize::from(self.io_owner()) {
            return;
        }
        let io = &mut self.io[cpu];
        let command = io[0x1a8];
        let address = u32::from_be_bytes(io[0x1a9..0x1ad].try_into().unwrap());
        let size_code = io[0x1a7] & 7;
        let remaining = match size_code {
            0 => 0,
            7 => 4,
            n => 0x100 << n,
        };
        self.card[cpu] = Transfer {
            address: if command == 0xb7 { address } else { 0 },
            remaining,
            kind: match command {
                0xb7 => 1,
                0xb8 => 2,
                0 => 3,
                _ => 0,
            },
        };
        if remaining == 0 {
            self.end_card(cpu);
        } else {
            io[0x1a6] |= 128;
            self.dma_card(cpu);
        }
    }

    pub fn read_card(&mut self, cpu: usize) -> u32 {
        let transfer = &mut self.card[cpu];
        if transfer.remaining == 0 {
            return u32::MAX;
        }
        let offset = transfer.address;
        let result = match transfer.kind {
            1 | 3 => u32::from_le_bytes(std::array::from_fn(|n| {
                let addr = offset.wrapping_add(n as u32) as usize;
                let addr = if transfer.kind == 3 {
                    addr & 0xfff
                } else {
                    addr
                };
                self.rom.get(addr).copied().unwrap_or(0xff)
            })),
            2 => chip_id(&self.rom),
            _ => u32::MAX,
        };
        transfer.address = (offset & !0xfff) | (offset.wrapping_add(4) & 0xfff);
        transfer.remaining -= 4;
        if transfer.remaining == 0 {
            self.end_card(cpu);
        }
        result
    }

    fn end_card(&mut self, cpu: usize) {
        let io = &mut self.io[cpu];
        io[0x1a6] &= 127;
        io[0x1a7] &= 127;
        if io[0x1a1] & 64 != 0 {
            io[0x216] |= 8;
        }
    }

    pub(crate) fn io_owner(&self) -> bool {
        self.io[0][0x205] & 8 != 0
    }
}

/// A consistent identity for the virtual card, using the header capacity.
pub fn chip_id(rom: &[u8]) -> u32 {
    let capacity = rom.get(0x14).copied().unwrap_or(0);
    let size = match capacity {
        0..=11 => ((1u32 << capacity) / 8).saturating_sub(1),
        _ => 0xff,
    };
    0xc2 | (size << 8)
}

#[cfg(test)]
mod tests {
    use crate::{
        arm7::ArmBus,
        machine::{Bus, Memory},
    };
    use std::sync::Arc;

    #[test]
    fn normal_read_sets_ready_and_interrupts_on_completion() {
        let mut rom = vec![0; 0x9000];
        rom[0x8120..0x8124].copy_from_slice(&[1, 2, 3, 4]);
        let mut memory = Memory {
            rom: Arc::new(rom),
            ..Memory::default()
        };
        let mut bus = Bus(&mut memory, 0);
        bus.write16(0x040001a0, 0xc000);
        bus.write32(0x040001a8, 0x810000b7);
        bus.write32(0x040001ac, 0x20);
        bus.write32(0x040001a4, 0x87000000);
        assert_eq!(bus.read32(0x040001a4) & 0x80800000, 0x80800000);
        assert_eq!(bus.read32(0x04100010), 0x04030201);
        assert_eq!(bus.read32(0x040001a4) & 0x80800000, 0);
        assert_ne!(bus.read8(0x04000216) & 8, 0);
    }
}
