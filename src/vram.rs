//! The nine VRAM banks can be assigned to different hardware blocks.

const BANK_START: [usize; 10] = [
    0, 0x20000, 0x40000, 0x60000, 0x80000, 0x90000, 0x94000, 0x98000, 0xa0000, 0xa4000,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Lcdc,
    Arm7,
    BgA,
    BgB,
    ObjA,
    ObjB,
    /// Extended palettes.
    BgPalA,
    BgPalB,
    ObjPalA,
    ObjPalB,
    TexImage,
    TexPal,
}

const VIEWS: [View; 12] = [
    View::Lcdc,
    View::Arm7,
    View::BgA,
    View::BgB,
    View::ObjA,
    View::ObjB,
    View::BgPalA,
    View::BgPalB,
    View::ObjPalA,
    View::ObjPalB,
    View::TexImage,
    View::TexPal,
];

/// Every bank starts and ends on a 16 KiB page. The LCDC view spans 41.
pub const PAGE: usize = 0x4000;
const PAGES: usize = 41;

/// For each page of a view, the pages of video memory behind it, as bits.
#[derive(Clone, Copy)]
pub struct Map([u64; PAGES]);

impl Map {
    pub fn new(io: &[u8], view: View) -> Self {
        let mut map = Self([0; PAGES]);
        for bank in 0..9 {
            let control = io[0x240 + bank + usize::from(bank >= 7)];
            if control & 128 == 0 {
                continue;
            }
            let offset = usize::from(control >> 3 & 3);
            let small = (offset & 1) * 0x4000 + (offset & 2) * 0x8000;
            let base = match (view, bank, control & 7) {
                (View::Lcdc, _, 0) => BANK_START[bank],
                (View::BgA, 0..=3, 1) | (View::TexImage, 0..=3, 3) => offset * 0x20000,
                (View::ObjA, 0..=1, 2) | (View::Arm7, 2..=3, 2) if offset < 2 => offset * 0x20000,
                (View::BgA, 4, 1) | (View::ObjA, 4, 2) | (View::TexPal, 4, 3) => 0,
                (View::BgA, 5..=6, 1) | (View::ObjA, 5..=6, 2) | (View::TexPal, 5..=6, 3) => small,
                (View::BgB, 2, 4) | (View::BgB, 7, 1) | (View::ObjB, 3, 4) | (View::ObjB, 8, 2) => {
                    0
                }
                (View::BgB, 8, 1) => 0x8000,
                (View::BgPalA, 4, 4) | (View::BgPalB, 7, 2) => 0,
                (View::BgPalA, 5..=6, 4) => (offset & 1) * 0x4000,
                (View::ObjPalA, 5..=6, 5) | (View::ObjPalB, 8, 3) => 0,
                _ => continue,
            };
            for at in (BANK_START[bank]..BANK_START[bank + 1]).step_by(PAGE) {
                if let Some(page) = self::page(&mut map, base + at - BANK_START[bank]) {
                    *page |= 1 << (at / PAGE);
                }
            }
        }
        map
    }

    /// Every view, in the order of [`View`].
    pub fn all(io: &[u8]) -> [Self; 12] {
        VIEWS.map(|view| Self::new(io, view))
    }

    pub fn offsets(&self, addr: usize) -> impl Iterator<Item = usize> + use<> {
        let mut pages = self.0.get(addr / PAGE).copied().unwrap_or(0);
        std::iter::from_fn(move || {
            (pages != 0).then(|| {
                let page = pages.trailing_zeros() as usize;
                pages &= pages - 1;
                page * PAGE + addr % PAGE
            })
        })
    }

    #[inline]
    pub fn read(&self, vram: &[u8], addr: usize) -> u8 {
        self.offsets(addr)
            .fold(0, |byte, offset| byte | vram[offset])
    }

    #[inline]
    pub fn read16(&self, vram: &[u8], addr: usize) -> u16 {
        self.offsets(addr & !1).fold(0, |half, offset| {
            half | u16::from_le_bytes([vram[offset], vram[offset + 1]])
        })
    }

    /// Copy the start of the view out as one block.
    pub fn copy(&self, vram: &[u8], out: &mut [u8]) {
        for (i, page) in out.chunks_mut(PAGE).enumerate() {
            page.fill(0);
            for at in self.offsets(i * PAGE) {
                for (to, from) in page.iter_mut().zip(&vram[at..]) {
                    *to |= from;
                }
            }
        }
    }
}

fn page(map: &mut Map, addr: usize) -> Option<&mut u64> {
    map.0.get_mut(addr / PAGE)
}

pub fn cpu_view(cpu: usize, addr: u32) -> Option<(View, usize)> {
    let offset = addr as usize;
    match (cpu, addr) {
        (1, 0x06000000..=0x0603ffff) => Some((View::Arm7, offset & 0x3ffff)),
        (0, 0x06000000..=0x061fffff) => Some((View::BgA, offset & 0x7ffff)),
        (0, 0x06200000..=0x063fffff) => Some((View::BgB, offset & 0x1ffff)),
        (0, 0x06400000..=0x065fffff) => Some((View::ObjA, offset & 0x3ffff)),
        (0, 0x06600000..=0x067fffff) => Some((View::ObjB, offset & 0x1ffff)),
        (0, 0x06800000..=0x068a3fff) => Some((View::Lcdc, offset - 0x06800000)),
        _ => None,
    }
}

#[test]
fn overlapping_banks_share_writes_and_or_reads() {
    use crate::{
        arm7::ArmBus,
        machine::{Bus, Memory},
    };
    let mut memory = Memory::default();
    let mut bus = Bus(&mut memory, 0);
    bus.write8(0x04000240, 0x80);
    bus.write8(0x04000241, 0x80);
    bus.write16(0x06800000, 0x0500);
    bus.write16(0x06820000, 0x0a00);
    bus.write8(0x04000240, 0x81);
    bus.write8(0x04000241, 0x81);
    assert_eq!(bus.read16(0x06000000), 0x0f00);
    bus.write16(0x06000000, 123);
    bus.write8(0x04000240, 0x80);
    bus.write8(0x04000241, 0x80);
    assert_eq!(bus.read16(0x06800000), 123);
    assert_eq!(bus.read16(0x06820000), 123);
}
