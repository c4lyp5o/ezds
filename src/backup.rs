//! The save chip on a DS game card, behind the auxiliary SPI port.
//!
//! The image header does not name the chip. A blank one reads as 0xff at every
//! address, so its address width only matters once the game writes. By then a
//! page read, whose length includes the address, has given the width away.
use crate::{
    machine::Memory,
    state::{Reader, Writer},
};

/// The largest chip fitted to a DS card.
const LARGEST: usize = 8 << 20;
/// The longest write is a flash page with its command and address.
const LONGEST_WRITE: usize = 4 + 256;

#[derive(Clone, Default)]
pub struct Backup {
    data: Vec<u8>,
    /// Address bytes per command: 1 or 2 for EEPROM and FRAM, 3 for flash.
    /// Zero until it is known.
    width: u8,
    enabled: bool,
    status: u8,
    /// Bytes sent since the chip was selected.
    count: u32,
    address: u32,
    /// The command in progress. Only writes keep more than its address.
    sent: Vec<u8>,
    changed: bool,
}

impl Backup {
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Put a saved chip in. An empty file is a blank chip.
    pub fn insert(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() > LARGEST {
            return Err("save file is larger than any DS save chip".into());
        }
        *self = Self {
            data: data.to_vec(),
            width: match data.len() {
                0 => 0,
                1..=0x200 => 1,
                0x201..=0x1_0000 => 2,
                _ => 3,
            },
            ..Self::default()
        };
        Ok(())
    }

    /// The console went off: forget a command half sent.
    pub fn power_off(&mut self) {
        *self = Self {
            data: std::mem::take(&mut self.data),
            width: self.width,
            changed: self.changed,
            ..Self::default()
        };
    }

    pub fn changed(&self) -> bool {
        self.changed
    }

    pub fn set_changed(&mut self, changed: bool) {
        self.changed = changed;
    }

    fn transfer(&mut self, value: u8, hold: bool) -> u8 {
        let at = self.count as usize;
        self.count = self.count.saturating_add(1);
        let writes = matches!(self.sent.first(), Some(0x01 | 0x02 | 0x0a | 0xd8 | 0xdb));
        if at < 4 || (writes && at < LONGEST_WRITE) {
            self.sent.push(value);
        }
        let result = match self.sent[0] {
            _ if at == 0 => 0xff,
            0x05 => {
                let unused = if self.width == 1 { 0xf0 } else { 0 };
                self.status | u8::from(self.enabled) << 1 | unused
            }
            0x03 | 0x0b if self.width != 0 => self.read(at),
            _ => 0xff,
        };
        if !hold {
            self.finish();
        }
        result
    }

    fn read(&mut self, at: usize) -> u8 {
        let width = usize::from(self.width);
        // Fast flash reads send one idle byte after the address.
        let skip = usize::from(self.width == 3 && self.sent[0] == 0x0b);
        if at <= width {
            if at == width {
                self.address = self.target();
            }
            return 0xff;
        }
        if at <= width + skip {
            return 0xff;
        }
        let value = self.data.get(self.address as usize).copied();
        self.address = self.address.wrapping_add(1);
        value.unwrap_or(0xff)
    }

    /// The address in `sent`. Small EEPROMs keep its ninth bit in the command.
    fn target(&self) -> u32 {
        let width = usize::from(self.width);
        let high = u32::from(self.width == 1 && self.sent[0] & 8 != 0);
        self.sent[1..=width]
            .iter()
            .fold(high, |address, &byte| address << 8 | u32::from(byte))
    }

    /// The chip acts on a command when the game deselects it.
    fn finish(&mut self) {
        let sent = std::mem::take(&mut self.sent);
        let count = std::mem::take(&mut self.count);
        let command = sent[0];
        if self.width == 0 {
            self.width = match (command, count) {
                // A 256-byte page read, with one to three address bytes.
                (0x03 | 0x0b, 258..=260) => (count - 257) as u8,
                (0xd8 | 0xdb, 4) => 3,
                // Pages are an even size, so an odd length has a two-byte
                // address. Only flash has pages of 256 bytes.
                (0x02 | 0x0a, 4..) if count % 2 == 1 => 2,
                (0x02 | 0x0a, 260) => 3,
                (0x02 | 0x0a, 4..) => 1,
                _ => 0,
            };
        }
        match command {
            0x04 => self.enabled = false,
            0x06 => self.enabled = true,
            0x01 | 0x02 | 0x0a | 0xd8 | 0xdb if self.enabled => {
                self.sent = sent;
                self.write();
                self.sent.clear();
                self.enabled = false;
            }
            _ => (),
        }
    }

    fn write(&mut self) {
        let command = self.sent[0];
        if command == 1 {
            // The write-protect bits.
            self.status = self.sent.get(1).copied().unwrap_or(0) & 0x8c;
            return;
        }
        let width = usize::from(self.width);
        if width == 0 || self.sent.len() <= width {
            return;
        }
        let start = self.target() as usize;
        let bytes = self.sent.split_off(width + 1);
        let (start, len) = match command {
            0xd8 => (start & !0xffff, 0x1_0000),
            0xdb => (start & !0xff, 0x100),
            _ => (start, bytes.len()),
        };
        self.reach(start + len);
        let Some(cells) = self.data.get_mut(start..start + len) else {
            return;
        };
        if matches!(command, 0xd8 | 0xdb) {
            cells.fill(0xff);
        } else if command == 2 && width == 3 {
            // Programming flash can only clear bits.
            for (cell, byte) in cells.iter_mut().zip(bytes) {
                *cell &= byte;
            }
        } else {
            cells.copy_from_slice(&bytes);
        }
        self.changed = true;
    }

    /// Grow to the next chip size that holds `end` bytes.
    fn reach(&mut self, end: usize) {
        let (smallest, largest) = match self.width {
            1 => (0x200, 0x200),
            2 => (0x2000, 0x1_0000),
            _ => (0x4_0000, LARGEST),
        };
        let size = end.next_power_of_two().clamp(smallest, largest);
        if self.data.len() < size {
            self.data.resize(size, 0xff);
        }
    }

    pub fn save(&self, w: &mut Writer) {
        w.bytes(&[self.width, self.status, u8::from(self.enabled)]);
        w.u32(self.count);
        w.u32(self.address);
        for bytes in [&self.sent, &self.data] {
            w.u32(bytes.len() as u32);
            w.bytes(bytes);
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        let old = std::mem::take(self);
        self.width = r.u8()?;
        self.status = r.u8()?;
        self.enabled = r.bool()?;
        self.count = r.u32()?;
        self.address = r.u32()?;
        for (bytes, most) in [(&mut self.sent, LONGEST_WRITE), (&mut self.data, LARGEST)] {
            let len = r.u32()? as usize;
            if len > most {
                return Err("invalid save chip".into());
            }
            *bytes = r.bytes(len)?.to_vec();
        }
        if self.width > 3 || (self.count == 0) != self.sent.is_empty() {
            return Err("invalid save chip".into());
        }
        self.changed = old.changed || old.data != self.data;
        Ok(())
    }
}

impl Memory {
    /// A byte written to AUXSPIDATA. The reply replaces it.
    pub fn backup_transfer(&mut self, cpu: usize, value: u8) {
        if cpu != usize::from(self.io_owner()) {
            return;
        }
        let hold = self.io[cpu][0x1a0] & 64 != 0;
        // Cards with an infrared port (their game codes start with I) put it
        // in front of the chip. A leading zero passes the rest through.
        let infrared = self.rom.get(12) == Some(&b'I');
        let reply = if infrared && !self.infrared_passed {
            self.infrared_passed = value == 0;
            0xff
        } else {
            self.backup.transfer(value, hold)
        };
        if !hold {
            self.infrared_passed = false;
        }
        self.io[cpu][0x1a2] = reply;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{arm7::ArmBus, machine::Bus};

    fn send(chip: &mut Backup, bytes: &[u8], read: usize) -> Vec<u8> {
        let total = bytes.len() + read;
        let all = (0..total)
            .map(|i| chip.transfer(bytes.get(i).copied().unwrap_or(0), i + 1 < total))
            .collect::<Vec<_>>();
        all[bytes.len()..].to_vec()
    }

    #[test]
    fn page_reads_reveal_the_address_width() {
        for (address, size) in [
            (&[0x40][..], 0x200),
            (&[0x01, 0x40], 0x2000),
            (&[0, 0x01, 0x40], 0x4_0000),
        ] {
            let mut chip = Backup::default();
            let with = |command, data: &[u8]| [&[command], address, data].concat();
            assert_eq!(send(&mut chip, &with(3, &[]), 256), [0xff; 256]);
            // Ignored until writes are enabled.
            send(&mut chip, &with(2, &[1, 2]), 0);
            assert!(chip.data().is_empty());
            send(&mut chip, &[6], 0);
            assert_eq!(send(&mut chip, &[5], 1)[0] & 3, 2);
            send(&mut chip, &with(2, &[1, 2]), 0);
            assert_eq!(send(&mut chip, &[5], 1)[0] & 3, 0);
            assert_eq!(send(&mut chip, &with(3, &[]), 3), [1, 2, 0xff]);
            assert_eq!(chip.data().len(), size);
            assert!(chip.changed());

            let mut other = Backup::default();
            other.insert(chip.data()).unwrap();
            assert_eq!(send(&mut other, &with(3, &[]), 3), [1, 2, 0xff]);
            assert!(!other.changed());
        }
    }

    #[test]
    fn small_eeprom_reaches_its_upper_half() {
        let mut chip = Backup::default();
        chip.insert(&[0; 0x200]).unwrap();
        send(&mut chip, &[6], 0);
        send(&mut chip, &[0x0a, 0x10, 7], 0);
        assert_eq!(chip.data()[0x110], 7);
        assert_eq!(send(&mut chip, &[0x0b, 0x10], 1), [7]);
    }

    #[test]
    fn flash_erases_programs_and_grows() {
        let mut chip = Backup::default();
        chip.insert(&vec![0; 0x4_0000]).unwrap();
        for command in [
            &[0xdb, 0, 1, 0][..],
            &[2, 0, 1, 0, 0xf0],
            &[2, 0, 1, 0, 0x3c],
            &[0x0a, 4, 0, 0, 9],
        ] {
            send(&mut chip, &[6], 0);
            send(&mut chip, command, 0);
        }
        assert_eq!(chip.data()[0xff..0x102], [0, 0x30, 0xff]);
        assert_eq!(chip.data().len(), 0x8_0000);
        assert_eq!(send(&mut chip, &[0x0b, 4, 0, 0, 0], 1), [9]);
    }

    #[test]
    fn a_state_resumes_a_write_in_progress() {
        let mut chip = Backup::default();
        chip.insert(&[0; 0x2000]).unwrap();
        send(&mut chip, &[6], 0);
        for byte in [2, 0, 5] {
            chip.transfer(byte, true);
        }
        let mut w = Writer::new();
        chip.save(&mut w);
        let mut other = Backup::default();
        let mut r = Reader::new(&w.bytes);
        other.load(&mut r).unwrap();
        r.finish().unwrap();
        other.transfer(8, false);
        assert_eq!(other.data()[5], 8);
        assert!(other.changed());
    }

    #[test]
    fn infrared_cards_pass_commands_through() {
        let mut memory = Memory {
            rom: std::sync::Arc::new(b"            IPKE".to_vec()),
            ..Memory::default()
        };
        memory.backup.insert(&vec![42; 0x8_0000]).unwrap();
        memory.io[0][0x205] = 8;
        let mut bus = Bus(&mut memory, 1);
        bus.write16(0x0400_01a0, 0xa040);
        for byte in [0, 3, 0, 0, 0] {
            bus.write8(0x0400_01a2, byte);
        }
        bus.write16(0x0400_01a0, 0xa000);
        bus.write16(0x0400_01a2, 0);
        assert_eq!(bus.read16(0x0400_01a2), 42);
        assert_eq!(bus.read16(0x0400_01a0), 0xa000);
    }
}
