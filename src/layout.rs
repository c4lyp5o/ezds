//! Where the two screens are on the desktop's 512 by 448 surface, one surface
//! pixel to a DS pixel.
use crate::fb::Framebuffer;

/// The surface.
pub const W: usize = 512;
pub const H: usize = 448;

/// How the screens are arranged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screens {
    #[default]
    Stacked,
    /// The touch screen first.
    StackedSwapped,
    Sides,
    SidesSwapped,
}

impl Screens {
    pub const ALL: [Self; 4] = [
        Self::Stacked,
        Self::StackedSwapped,
        Self::Sides,
        Self::SidesSwapped,
    ];

    /// The name in the settings file.
    pub fn name(self) -> &'static str {
        ["stacked", "stacked-swapped", "sides", "sides-swapped"][self as usize]
    }

    pub fn label(self) -> &'static str {
        ["stacked", "touch on top", "side by side", "touch left"][self as usize]
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    /// The top left corners of the top screen and the touch screen.
    pub fn corners(self) -> [(usize, usize); 2] {
        match self {
            Self::Stacked => [(128, 32), (128, 224)],
            Self::StackedSwapped => [(128, 224), (128, 32)],
            Self::Sides => [(0, 128), (256, 128)],
            Self::SidesSwapped => [(256, 128), (0, 128)],
        }
    }

    /// The point of the touch screen at (x, y), if it is on it.
    pub fn touch(self, x: i32, y: i32) -> Option<(u8, u8)> {
        let (left, top) = self.corners()[1];
        let (x, y) = (x - left as i32, y - top as i32);
        ((0..256).contains(&x) && (0..192).contains(&y)).then_some((x as u8, y as u8))
    }

    /// The point of the touch screen nearest to (x, y).
    pub fn nearest(self, x: i32, y: i32) -> (u8, u8) {
        let (left, top) = self.corners()[1];
        let (x, y) = (x - left as i32, y - top as i32);
        (x.clamp(0, 255) as u8, y.clamp(0, 191) as u8)
    }

    /// Draw a frame's pixels, the top screen's and then the touch screen's.
    pub fn paint(self, fb: &mut Framebuffer, pixels: &[u32]) {
        for (i, row) in pixels.as_chunks::<256>().0.iter().enumerate() {
            let (x, y) = self.corners()[i / 192];
            let start = (y + i % 192) * W + x;
            fb.pixels_mut()[start..start + 256].copy_from_slice(row)
        }
    }
}

#[test]
fn screen_corners() {
    for screens in Screens::ALL {
        let [(a, b), (x, y)] = screens.corners().map(|(x, y)| (x as i32, y as i32));
        assert_eq!(screens.touch(x, y), Some((0, 0)));
        assert_eq!(screens.touch(x + 255, y + 191), Some((255, 191)));
        assert_eq!(screens.touch(a, b), None);
        assert_eq!(screens.nearest(x + 300, y - 9), (255, 0));
        assert_eq!(Screens::from_name(screens.name()), Some(screens));
        let mut fb = Framebuffer::new(W, H);
        let pixels: Vec<u32> = (0..256 * 384).map(|i| 1 + i / (256 * 192)).collect();
        screens.paint(&mut fb, &pixels);
        assert_eq!(fb.pixel(a as usize, b as usize), 1);
        assert_eq!(fb.pixel(x as usize + 255, y as usize + 191), 2);
    }
}
