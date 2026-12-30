//! ARM7 serial bus devices used during game startup.
use crate::state::{Reader, Writer};

/// The end of the firmware chip: Wi-Fi settings, then two copies of the
/// user's. Games fill the Wi-Fi part in when they find it blank.
const WRITABLE: usize = 0x3fa00;
const LEN: usize = 0x600;

pub fn settings() -> [u8; 256] {
    let mut data = [0xff; 256];
    data[..0x74].fill(0);
    data[0] = 5;
    data[3] = 1;
    data[4] = 1;
    for (i, ch) in "ezds".encode_utf16().enumerate() {
        data[6 + 2 * i..8 + 2 * i].copy_from_slice(&ch.to_le_bytes());
    }
    data[0x1a] = 4;
    // The touch panel synthesizes raw coordinates at 16 units per pixel.
    data[0x58..0x64].copy_from_slice(&[16, 0, 16, 0, 1, 1, 0xf0, 0x0f, 0xf0, 0x0b, 255, 191]);
    data[0x64] = 1;
    let crc = data[..0x70]
        .iter()
        .copied()
        .fold(0xffff, crate::bios::crc16_byte);
    data[0x72..0x74].copy_from_slice(&crc.to_le_bytes());
    data
}

pub struct Spi {
    device: u8,
    command: u8,
    phase: u8,
    address: u32,
    power: [u8; 4],
    settings: Vec<u8>,
    enabled: bool,
}

impl Default for Spi {
    fn default() -> Self {
        Self {
            device: 0,
            command: 0,
            phase: 0,
            address: 0,
            power: [13, 0, 0, 0],
            settings: [vec![0xff; 0x400], settings().to_vec(), settings().to_vec()].concat(),
            enabled: false,
        }
    }
}

impl Spi {
    pub fn select(&mut self, control: u8) {
        let device = control & 3;
        if control & 128 == 0 || self.device != device {
            self.phase = 0;
        }
        self.device = device;
    }

    pub fn transfer(&mut self, control: u8, value: u8) -> u8 {
        self.select(control);
        if control & 128 == 0 {
            return 0;
        }
        let result = match (self.device, self.phase) {
            (_, 0) => {
                if self.device == 1 {
                    self.start(value);
                }
                self.command = value;
                self.address = 0;
                0
            }
            (0, _) => match self.power.get_mut(usize::from(self.command & 127)) {
                Some(reg) if self.command & 128 != 0 => *reg,
                Some(reg) if self.command != 1 => {
                    *reg = value;
                    0
                }
                _ => 0,
            },
            (1, 1..=3) if matches!(self.command, 2 | 3 | 0x0a | 0xd8 | 0xdb) => {
                self.address = (self.address << 8) | u32::from(value);
                0
            }
            (1, _) if self.command == 3 => {
                let addr = self.address as usize & 0x3ffff;
                self.address = self.address.wrapping_add(1);
                match addr {
                    0x1d => 0xff,
                    0x20 => 0xc0,
                    0x21 => 0x7f,
                    WRITABLE.. => self.settings[addr - WRITABLE],
                    _ => 0xff,
                }
            }
            (1, _) if matches!(self.command, 2 | 0x0a) => {
                let addr = self.address as usize & 0x3ffff;
                self.address = self.address.wrapping_add(1);
                if self.enabled && addr >= WRITABLE {
                    let cell = &mut self.settings[addr - WRITABLE];
                    *cell = if self.command == 2 {
                        *cell & value
                    } else {
                        value
                    };
                }
                0xff
            }
            (1, _) if self.command == 5 => u8::from(self.enabled) << 1,
            _ => 0xff,
        };
        self.phase = if control & 8 == 0 {
            if self.device == 1 {
                self.finish();
            }
            0
        } else {
            self.phase.saturating_add(1)
        };
        result
    }

    fn start(&mut self, command: u8) {
        match command {
            4 => self.enabled = false,
            6 => self.enabled = true,
            _ => (),
        }
    }

    /// Erasing happens, and writing ends, when the chip is deselected.
    fn finish(&mut self) {
        if !matches!(self.command, 2 | 0x0a | 0xd8 | 0xdb) {
            return;
        }
        let len = match self.command {
            0xd8 => 0x1_0000,
            0xdb => 0x100,
            _ => 0,
        };
        if self.enabled && len != 0 {
            let start = self.address as usize & 0x3ffff & !(len - 1);
            for addr in start.max(WRITABLE)..start + len {
                if let Some(cell) = self.settings.get_mut(addr - WRITABLE) {
                    *cell = 0xff;
                }
            }
        }
        self.enabled = false;
    }

    pub fn save_chip(&self, w: &mut Writer) {
        w.bool(self.enabled);
        w.bytes(&self.settings);
    }

    pub fn load_chip(&mut self, r: &mut Reader) -> Result<(), String> {
        self.enabled = r.bool()?;
        self.settings.copy_from_slice(r.bytes(LEN)?);
        Ok(())
    }

    pub fn save(&self, w: &mut Writer) {
        w.bytes(&[self.device, self.command, self.phase]);
        w.u32(self.address);
        w.bytes(&self.power);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        self.device = r.u8()?;
        self.command = r.u8()?;
        self.phase = r.u8()?;
        self.address = r.u32()?;
        self.power.copy_from_slice(r.bytes(4)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        arm7::ArmBus,
        machine::{Bus, Memory},
    };

    #[test]
    fn save_and_resume_an_active_read() {
        use super::*;
        let mut spi = Spi::default();
        for byte in [3, 3, 0xfe, 0] {
            spi.transfer(0x89, byte);
        }
        let mut w = Writer::new();
        spi.save(&mut w);
        let mut restored = Spi::default();
        let mut r = Reader::new(&w.bytes);
        restored.load(&mut r).unwrap();
        r.finish().unwrap();
        for byte in settings().into_iter().take(0x74) {
            assert_eq!(restored.transfer(0x89, 0), byte);
        }
    }

    #[test]
    fn wifi_settings_can_be_written() {
        use super::*;
        let mut spi = Spi::default();
        let mut send = |bytes: &[u8]| {
            let last = bytes.len() - 1;
            let reply: Vec<u8> = (0..=last)
                .map(|i| spi.transfer(if i < last { 0x89 } else { 0x81 }, bytes[i]))
                .collect();
            reply[last]
        };
        send(&[0x0a, 3, 0xfa, 1, 7]);
        assert_eq!(send(&[3, 3, 0xfa, 1, 0]), 0xff);
        send(&[6]);
        assert_eq!(send(&[5, 0]), 2);
        send(&[0x0a, 3, 0xfa, 1, 7]);
        assert_eq!(send(&[5, 0]), 0);
        assert_eq!(send(&[3, 3, 0xfa, 1, 0]), 7);
        send(&[6]);
        send(&[0xdb, 3, 0xfa, 0]);
        assert_eq!(send(&[3, 3, 0xfa, 1, 0]), 0xff);
        assert_eq!(send(&[3, 3, 0xff, 0, 0]), 5);
    }

    #[test]
    fn settings_read_and_power_register_roundtrip() {
        let mut memory = Memory::default();
        let mut bus = Bus(&mut memory, 1);
        let mut transfer = |control: u8, byte: u8| {
            bus.write8(0x040001c1, control);
            bus.write8(0x040001c2, byte);
            bus.read8(0x040001c2)
        };
        for byte in [3, 3, 0xfe, 0] {
            transfer(0x89, byte);
        }
        assert_eq!(transfer(0x89, 0), 5);
        assert_eq!(transfer(0x81, 0), 0);
        transfer(0x88, 0);
        transfer(0x80, 12);
        transfer(0x88, 128);
        assert_eq!(transfer(0x80, 0), 12);
    }
}
