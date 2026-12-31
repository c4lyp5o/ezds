//! Drawing 3D on the computer's own graphics chip, finer than the console
//! does: what is asked of it, and how to start it. The drawing itself is in
//! `hard.rs`, which needs the feature `gl`.
//!
//! It only makes the picture. What a program can read back, a display capture,
//! always comes from [`crate::raster`], so games run the same with it.
use crate::{
    gx::{Corner, Polygon},
    raster::{HEIGHT, Pixel, Raster, WIDTH},
};

/// How many times finer it can draw, each way. 0 is off.
pub const SCALES: [u32; 3] = [0, 2, 4];

/// The setting after `scale`, round and round.
pub fn next(scale: u32) -> u32 {
    let i = SCALES.iter().position(|&s| s == scale).unwrap_or(0);
    SCALES[(i + 1) % SCALES.len()]
}

pub fn label(scale: u32) -> String {
    match scale {
        0 => "Acceleration: off".into(),
        n => format!("Acceleration: {n}x"),
    }
}

/// What a 3D picture is made from.
pub struct Work<'a> {
    pub io: &'a [u8],
    pub images: &'a [u8],
    pub palettes: &'a [u8],
    pub polygons: &'a [Polygon],
    pub mode: u32,
}

pub trait Renderer {
    /// Start on a picture. It may go on by itself after this returns.
    fn start(&mut self, work: &Work);
    /// Wait for the picture started last. `out` has room for all its dots.
    fn finish(&mut self, out: &mut [Pixel]);
}

/// The graphics chip at work, and its last picture.
pub struct Fine {
    renderer: Box<dyn Renderer>,
    pub scale: usize,
    pub pixels: Vec<Pixel>,
}

impl Fine {
    pub fn new(scale: u32) -> Result<Self, String> {
        let renderer = open(scale)?;
        let scale = scale as usize;
        let pixels = vec![Pixel::default(); WIDTH * HEIGHT * scale * scale];
        let mut fine = Self {
            renderer,
            scale,
            pixels,
        };
        if !fine.draws_right() {
            return Err("the graphics chip draws wrong".into());
        }
        fine.pixels.fill(Pixel::default());
        Ok(fine)
    }

    /// Whether a small picture comes out as the software draws it. Some drivers
    /// take everything and report no error, but draw something else.
    fn draws_right(&mut self) -> bool {
        let mut raster = Raster::default();
        for (i, v) in raster.images.iter_mut().enumerate() {
            *v = (i / 5 * 7) as u8;
        }
        for (i, v) in raster.palettes.iter_mut().enumerate() {
            *v = (i * 11) as u8;
        }
        let mut io = vec![0; 0x400];
        // Textures, blending and outlines, before a solid color.
        io[0x60] = 1 | 8 | 32;
        io[0x330..0x340].copy_from_slice(&[0xe0, 3, 0x1f, 0].repeat(4));
        io[0x350..0x356].copy_from_slice(&[0x33, 0x22, 31, 63, 0xff, 0x7f]);
        let rectangle = |attr: u32, texture: u32, [x, y, z]: [i32; 3], color: [i32; 3]| Polygon {
            attr,
            texture,
            palette: 0,
            corners: [[0, 0], [0, 90], [120, 90], [120, 0]]
                .map(|[dx, dy]| Corner {
                    x: x + dx,
                    y: y + dy,
                    fine: [(x + dx) * 16, (y + dy) * 16],
                    z: z * 0x20_0000,
                    w: 0x1000,
                    color,
                    // Just inside a texel, so that finer dots are in it too.
                    texture: [dx * 16 + 2, dy * 16 + 2],
                })
                .into(),
        };
        let solid = 31 << 16;
        let polygons = [
            rectangle(solid | 1 << 24, 0, [10, 10, 2], [60, 20, 5]),
            // Sixteen colors, 64 by 64, over and over.
            rectangle(solid | 9 << 24, 0x0db3_0000, [90, 60, 1], [63, 63, 63]),
            rectangle(12 << 16 | 2 << 24, 0, [60, 90, 0], [5, 50, 60]),
        ];
        raster.draw(&io, &polygons, 0);
        self.draw(&Work {
            io: &io,
            images: &raster.images,
            palettes: &raster.palettes,
            polygons: &polygons,
            mode: 0,
        });
        let mut out = vec![Pixel::default(); WIDTH * HEIGHT];
        self.reduce(&mut out);
        let same = |(a, b): &(&Pixel, &Pixel)| {
            let mut parts = a.color.iter().zip(&b.color);
            parts.all(|(a, b)| a.abs_diff(*b) <= 3) && a.alpha.abs_diff(b.alpha) <= 1
        };
        // Edges may be a little different.
        raster.pixels.iter().zip(&out).filter(same).count() >= out.len() / 100 * 95
    }

    /// One whose pictures are all white.
    #[cfg(test)]
    pub fn blank(scale: usize) -> Self {
        struct White;
        impl Renderer for White {
            fn start(&mut self, _: &Work) {}
            fn finish(&mut self, out: &mut [Pixel]) {
                out.fill(Pixel {
                    color: [63; 3],
                    alpha: 31,
                });
            }
        }
        Self {
            renderer: Box::new(White),
            scale,
            pixels: vec![Pixel::default(); WIDTH * HEIGHT * scale * scale],
        }
    }

    /// Start on a picture. `pixels` has it after [`Self::finish`].
    pub fn start(&mut self, work: &Work) {
        self.renderer.start(work);
    }

    pub fn finish(&mut self) {
        self.renderer.finish(&mut self.pixels);
    }

    pub fn draw(&mut self, work: &Work) {
        self.start(work);
        self.finish();
    }

    /// The picture at the console's own size: the dot in the middle of each
    /// pixel.
    pub fn reduce(&self, out: &mut [Pixel]) {
        let (s, w) = (self.scale, WIDTH);
        for (y, row) in out.chunks_exact_mut(w).enumerate() {
            let line = &self.pixels[(y * s + s / 2) * w * s..][..w * s];
            for (to, dots) in row.iter_mut().zip(line.chunks_exact(s)) {
                *to = dots[s / 2];
            }
        }
    }
}

/// Finer versions of the pictures that display captures left in video memory.
/// Games that have 3D on both screens draw them in turns, and show a capture
/// of the one that has to wait.
pub struct Kept {
    /// What was captured into the first four banks, and the dots for each.
    colors: Vec<u16>,
    dots: Vec<u16>,
    size: usize,
}

impl Kept {
    /// The banks a capture can be in.
    const END: usize = 0x80000;

    pub fn new(scale: usize) -> Self {
        let size = scale * scale;
        Self {
            colors: vec![0; Self::END / 2],
            dots: vec![0; Self::END / 2 * size],
            size,
        }
    }

    /// Remember the dots of the pixel at the address `at`.
    pub fn keep(&mut self, at: usize, color: u16, dots: impl Iterator<Item = u16>) {
        self.colors[at / 2] = color;
        let to = &mut self.dots[at / 2 * self.size..][..self.size];
        to.iter_mut().zip(dots).for_each(|(to, dot)| *to = dot);
    }

    /// The dots of the pixel at `at`, if that still has this color.
    pub fn find(&self, at: usize, color: u16) -> Option<&[u16]> {
        let same = color != 0 && *self.colors.get(at / 2)? == color;
        same.then(|| &self.dots[at / 2 * self.size..][..self.size])
    }

    /// The memory at `at` has something else now.
    pub fn forget(&mut self, at: usize, length: usize) {
        if at < Self::END {
            self.colors[at / 2..(at + length) / 2].fill(0);
        }
    }
}

/// Start the graphics chip, to draw `scale` times finer.
#[cfg(feature = "gl")]
fn open(scale: u32) -> Result<Box<dyn Renderer>, String> {
    Ok(Box::new(crate::hard::Hard::new(scale as usize)?))
}

#[cfg(not(feature = "gl"))]
fn open(_: u32) -> Result<Box<dyn Renderer>, String> {
    Err("this build of ezds has no graphics acceleration".into())
}

#[test]
fn the_setting_goes_round() {
    let mut seen = vec![0];
    (0..3).for_each(|_| seen.push(next(*seen.last().unwrap())));
    assert_eq!(seen, [0, 2, 4, 0]);
    assert_eq!(label(4), "Acceleration: 4x");
}

/// The software in place of a graphics chip, with a fault.
#[test]
fn a_chip_that_draws_wrong_is_noticed() {
    struct Chip(Raster, fn(Pixel) -> Pixel);
    impl Renderer for Chip {
        fn start(&mut self, work: &Work) {
            self.0.images.copy_from_slice(work.images);
            self.0.palettes.copy_from_slice(work.palettes);
            self.0.draw(work.io, work.polygons, work.mode);
        }
        fn finish(&mut self, out: &mut [Pixel]) {
            for (i, to) in out.iter_mut().enumerate() {
                let (x, y) = (i % (WIDTH * 2), i / (WIDTH * 2));
                *to = self.1(self.0.pixels[y / 2 * WIDTH + x / 2]);
            }
        }
    }
    let works = |fault| {
        let mut fine = Fine::blank(2);
        fine.renderer = Box::new(Chip(Raster::default(), fault));
        fine.draws_right()
    };
    assert!(works(|p| p));
    assert!(!works(|_| Pixel::default()), "nothing at all");
    let [mixed, faint]: [fn(Pixel) -> Pixel; 2] = [
        |p| Pixel {
            color: [p.color[2], p.color[1], p.color[0]],
            ..p
        },
        |p| Pixel {
            alpha: p.alpha / 2,
            ..p
        },
    ];
    assert!(!works(mixed) && !works(faint));
}
