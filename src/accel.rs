//! Drawing 3D on the computer's own graphics chip, finer than the console
//! does: what is asked of it, and how to start it. The drawing itself is in
//! `hard.rs`, which needs the feature `gl`.
//!
//! It only makes the picture. What a program can read back, a display capture,
//! always comes from [`crate::raster`], so games run the same with it.
use crate::{gx::Polygon, raster::Pixel};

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
    /// Draw a picture. `out` has room for all its dots.
    fn draw(&mut self, work: &Work, out: &mut [Pixel]);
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
        let pixels =
            vec![Pixel::default(); crate::raster::WIDTH * crate::raster::HEIGHT * scale * scale];
        Ok(Self {
            renderer,
            scale,
            pixels,
        })
    }

    /// One that draws nothing.
    #[cfg(test)]
    pub fn blank(scale: usize) -> Self {
        struct Nothing;
        impl Renderer for Nothing {
            fn draw(&mut self, _: &Work, _: &mut [Pixel]) {}
        }
        Self {
            renderer: Box::new(Nothing),
            scale,
            pixels: vec![
                Pixel::default();
                crate::raster::WIDTH * crate::raster::HEIGHT * scale * scale
            ],
        }
    }

    pub fn draw(&mut self, work: &Work) {
        self.renderer.draw(work, &mut self.pixels);
    }

    /// The picture at the console's own size: the dot in the middle of each
    /// pixel.
    pub fn reduce(&self, out: &mut [Pixel]) {
        let (s, w) = (self.scale, crate::raster::WIDTH);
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
