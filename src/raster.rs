//! The software 3D renderer: textures, depth, blending, fog and outlines.
use crate::{
    accel::Work,
    drawing::Scene,
    gx::{Corner, Polygon, widen},
    vram::View,
};
use std::sync::Mutex;

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 192;
/// Lines drawn as one piece of work.
const BAND: usize = 12;
/// With fewer polygons than this, threads cost more than they save.
const FEW: usize = 32;

/// A finished pixel: 6-bit red, green and blue, and 5-bit alpha.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Pixel {
    pub color: [u8; 3],
    pub alpha: u8,
}

#[derive(Clone, Copy, Default)]
struct Cell {
    pixel: Pixel,
    depth: i32,
    /// Polygon number of the opaque surface and of the last one blended over.
    solid: u8,
    glass: u8,
    fog: bool,
    stencil: bool,
    /// Whether the outline pass looks at this pixel.
    edge: bool,
}

const NO_GLASS: u8 = 0xff;

pub struct Raster {
    pub pixels: Vec<Pixel>,
    cells: Vec<Cell>,
    pub images: Vec<u8>,
    pub palettes: Vec<u8>,
    pub threads: usize,
}

impl Default for Raster {
    fn default() -> Self {
        Self {
            pixels: vec![Pixel::default(); WIDTH * HEIGHT],
            cells: vec![Cell::default(); WIDTH * HEIGHT],
            images: vec![0; 0x80000],
            palettes: vec![0; 0x18000],
            // One is left for the CPUs.
            threads: std::thread::available_parallelism().map_or(1, |n| (n.get() - 1).clamp(1, 4)),
        }
    }
}

struct Registers {
    control: u16,
    /// Pixels at or below this alpha are not drawn.
    least_alpha: i32,
    toon: [[i32; 3]; 32],
}

fn half(io: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([io[at], io[at + 1]])
}

fn color(c: u16) -> [i32; 3] {
    [0, 5, 10].map(|shift| widen(i32::from(c >> shift & 31)))
}

/// Values carried across a polygon. All but `z` are divided by `w` first, so
/// that they run in straight lines on the screen.
#[derive(Clone, Copy, Default)]
struct Point {
    z: f32,
    inv: f32,
    color: [f32; 3],
    texture: [f32; 2],
}

impl Point {
    fn new(c: &Corner) -> Self {
        let inv = 1.0 / c.w as f32;
        Self {
            z: c.z as f32,
            inv,
            color: c.color.map(|v| v as f32 * inv),
            texture: c.texture.map(|v| v as f32 * inv),
        }
    }
    fn mix(&self, to: &Self, at: f32) -> Self {
        let m = |a: f32, b: f32| a + (b - a) * at;
        Self {
            z: m(self.z, to.z),
            inv: m(self.inv, to.inv),
            color: std::array::from_fn(|i| m(self.color[i], to.color[i])),
            texture: std::array::from_fn(|i| m(self.texture[i], to.texture[i])),
        }
    }
}

struct Texture<'a> {
    images: &'a [u8],
    palettes: &'a [u8],
    format: u32,
    base: usize,
    palette: usize,
    width: i32,
    height: i32,
    params: u32,
}

impl<'a> Texture<'a> {
    fn new(raster: &'a Raster, p: &Polygon) -> Self {
        let format = p.texture >> 26 & 7;
        Self {
            images: &raster.images,
            palettes: &raster.palettes,
            format,
            base: (p.texture as usize & 0xffff) * 8,
            palette: p.palette as usize * if format == 2 { 8 } else { 16 },
            width: 8 << (p.texture >> 20 & 7),
            height: 8 << (p.texture >> 23 & 7),
            params: p.texture,
        }
    }

    fn image(&self, at: usize) -> u8 {
        self.images[at & 0x7ffff]
    }

    fn entry(&self, at: usize) -> u16 {
        let at = at & !1;
        self.palettes.get(at..at + 2).map_or(0, |b| half(b, 0))
    }

    fn wrap(&self, v: i32, size: i32, shift: u32) -> usize {
        let repeat = self.params >> (16 + shift) & 1 != 0;
        let flip = self.params >> (18 + shift) & 1 != 0;
        let at = if !repeat {
            v.clamp(0, size - 1)
        } else if flip && v & size != 0 {
            size - 1 - (v & (size - 1))
        } else {
            v & (size - 1)
        };
        at as usize
    }

    /// The color, 0-63, and alpha, 0-31, of one texel.
    fn texel(&self, s: i32, t: i32) -> ([i32; 3], i32) {
        let x = self.wrap(s, self.width, 0);
        let y = self.wrap(t, self.height, 1);
        let at = y * self.width as usize + x;
        let indexed = |index: u8| {
            let clear = index == 0 && self.params >> 29 & 1 != 0;
            let c = self.entry(self.palette + usize::from(index) * 2);
            (color(c), if clear { 0 } else { 31 })
        };
        match self.format {
            1 => {
                let v = self.image(self.base + at);
                let alpha = i32::from(v >> 5);
                let c = self.entry(self.palette + usize::from(v & 31) * 2);
                (color(c), alpha * 4 + alpha / 2)
            }
            2 => indexed(self.image(self.base + at / 4) >> (at % 4 * 2) & 3),
            3 => indexed(self.image(self.base + at / 2) >> (at % 2 * 4) & 15),
            4 => indexed(self.image(self.base + at)),
            5 => self.block(x, y),
            6 => {
                let v = self.image(self.base + at);
                let c = self.entry(self.palette + usize::from(v & 7) * 2);
                (color(c), i32::from(v >> 3))
            }
            7 => {
                let at = self.base + at * 2;
                let c = u16::from_le_bytes([self.image(at), self.image(at + 1)]);
                (color(c), if c & 0x8000 != 0 { 31 } else { 0 })
            }
            _ => ([63; 3], 31),
        }
    }

    /// Compressed 4x4 blocks. Slot 1 holds the palette choice for each.
    fn block(&self, x: usize, y: usize) -> ([i32; 3], i32) {
        let at = self.base + (y / 4 * (self.width as usize / 4) + x / 4) * 4;
        let index = self.image(at + y % 4) >> (x % 4 * 2) & 3;
        let info = 0x20000 + (at & 0x1ffff) / 2 + if at & 0x40000 != 0 { 0x10000 } else { 0 };
        let info = u16::from_le_bytes([self.image(info), self.image(info + 1)]);
        let palette = self.palette + usize::from(info & 0x3fff) * 4;
        let pick = |i: usize| color(self.entry(palette + i * 2));
        let blend = |a: i32, b: i32| {
            let (p, q) = (pick(0), pick(1));
            std::array::from_fn(|i| (p[i] * a + q[i] * b) / 8)
        };
        match (index, info >> 14) {
            (0 | 1, _) | (2, 0 | 2) | (3, 2) => (pick(usize::from(index)), 31),
            (2, 1) => (blend(4, 4), 31),
            (2, _) => (blend(5, 3), 31),
            (_, 3) => (blend(3, 5), 31),
            _ => ([0; 3], 0),
        }
    }
}

/// The polygons as they are drawn: solid ones first, the others from the top
/// down unless the program sorts them.
pub fn in_order(polygons: &[Polygon], mode: u32) -> Vec<&Polygon> {
    let bottom = |p: &Polygon| p.corners.iter().map(|c| c.y).max();
    let top = |p: &Polygon| p.corners.iter().map(|c| c.y).min();
    let (mut glass, solid): (Vec<_>, Vec<_>) = polygons.iter().partition(|p| p.translucent());
    if mode & 1 == 0 {
        glass.sort_by_key(|p| (bottom(p), top(p)));
    }
    solid.into_iter().chain(glass).collect()
}

impl Scene {
    /// Draw the polygons of the last swap.
    pub fn render_3d(&mut self, polygons: &[Polygon], mode: u32) {
        let raster = &mut self.raster;
        self.maps[View::TexImage as usize].copy(&self.vram, &mut raster.images);
        self.maps[View::TexPal as usize].copy(&self.vram, &mut raster.palettes);
        if let Some(fine) = &mut self.fine {
            fine.start(&Work {
                io: &self.now.io,
                images: &raster.images,
                palettes: &raster.palettes,
                polygons,
                mode,
            });
            self.started = Some(self.capturing);
            if !self.capturing {
                return;
            }
        }
        // A program can read a captured picture, so that is always this one.
        raster.draw(&self.now.io, polygons, mode);
    }

    /// Wait for the graphics chip, if it is at work on a picture.
    pub fn settle_3d(&mut self) {
        if let (Some(captured), Some(fine)) = (self.started.take(), &mut self.fine) {
            fine.finish();
            if !captured {
                fine.reduce(&mut self.raster.pixels);
            }
        }
    }
}

impl Raster {
    pub fn draw(&mut self, io: &[u8], polygons: &[Polygon], mode: u32) {
        let regs = Registers {
            control: half(io, 0x60),
            least_alpha: if half(io, 0x60) & 4 != 0 {
                i32::from(io[0x340] & 31)
            } else {
                0
            },
            toon: std::array::from_fn(|i| color(half(io, 0x380 + i * 2))),
        };
        let mut cells = std::mem::take(&mut self.cells);
        let order = in_order(polygons, mode);
        let draw = |(band, cells): (usize, &mut [Cell])| {
            let first = band * BAND;
            self.clear(io, &regs, first, cells);
            for p in &order {
                self.polygon(&regs, p, mode & 2 != 0, first as i32, cells);
            }
        };
        // Bands share nothing, so the picture is the same on any number of
        // threads. Each takes the next band when it is done with one.
        let threads = if order.len() < FEW { 1 } else { self.threads };
        let bands = Mutex::new(cells.chunks_mut(BAND * WIDTH).enumerate());
        let work = || {
            loop {
                let next = bands.lock().unwrap().next();
                let Some(band) = next else { break };
                draw(band);
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(work);
            }
            work();
        });
        if regs.control & 32 != 0 {
            outline(io, &mut cells);
        }
        if regs.control & 128 != 0 {
            fog(io, &regs, &mut cells);
        }
        for (pixel, cell) in self.pixels.iter_mut().zip(&cells) {
            *pixel = cell.pixel;
        }
        self.cells = cells;
    }

    fn clear(&self, io: &[u8], regs: &Registers, first: usize, cells: &mut [Cell]) {
        let rear = u32::from(half(io, 0x350)) | u32::from(half(io, 0x352)) << 16;
        let far =
            |v: u16| i32::from(v & 0x7fff) * 0x200 + if v & 0x7fff == 0x7fff { 0x1ff } else { 0 };
        let plain = Cell {
            pixel: Pixel {
                color: color(rear as u16).map(|c| c as u8),
                alpha: (rear >> 16 & 31) as u8,
            },
            depth: far(half(io, 0x354)),
            solid: (rear >> 24 & 63) as u8,
            glass: NO_GLASS,
            fog: rear & 0x8000 != 0,
            stencil: false,
            edge: false,
        };
        cells.fill(plain);
        if regs.control & 0x4000 == 0 {
            return;
        }
        // The rear picture and its depths fill texture slots 2 and 3.
        let (sx, sy) = (usize::from(io[0x356]), usize::from(io[0x357]));
        for (i, cell) in cells.iter_mut().enumerate() {
            let at = ((first + i / WIDTH + sy) % 256 * 256 + (i + sx) % 256) * 2;
            let c = half(&self.images, 0x40000 + at);
            let z = half(&self.images, 0x60000 + at);
            cell.pixel.color = color(c).map(|c| c as u8);
            cell.pixel.alpha = if c & 0x8000 != 0 { 31 } else { 0 };
            cell.depth = far(z);
            cell.fog = z & 0x8000 != 0;
        }
    }

    fn polygon(&self, regs: &Registers, p: &Polygon, by_w: bool, top: i32, cells: &mut [Cell]) {
        let count = p.corners.len();
        let first = p.corners.iter().map(|c| c.y).min().unwrap_or(0);
        let last = p.corners.iter().map(|c| c.y).max().unwrap_or(0);
        let end = last.max(first + 1).min(HEIGHT as i32);
        let lines = first.max(top)..end.min(top + (cells.len() / WIDTH) as i32);
        if lines.is_empty() {
            return;
        }
        let texture = Texture::new(self, p);
        let textured = regs.control & 1 != 0 && texture.format != 0;
        let points: Vec<Point> = p.corners.iter().map(Point::new).collect();
        let wire = p.alpha() == 0;
        for y in lines {
            let mut ends: [Option<(f32, Point)>; 2] = [None; 2];
            let mut meet = |x: f32, point: Point| {
                if ends[0].is_none_or(|(at, _)| x < at) {
                    ends[0] = Some((x, point));
                }
                if ends[1].is_none_or(|(at, _)| x > at) {
                    ends[1] = Some((x, point));
                }
            };
            for i in 0..count {
                let j = (i + 1) % count;
                let (a, b) = (&p.corners[i], &p.corners[j]);
                if first == last {
                    meet(a.x as f32, points[i]);
                } else if a.y != b.y && (a.y.min(b.y)..a.y.max(b.y)).contains(&y) {
                    // Downwards, so that neighbours round the same way.
                    let (a, b, p, q) = if a.y < b.y {
                        (a, b, &points[i], &points[j])
                    } else {
                        (b, a, &points[j], &points[i])
                    };
                    let at = (y - a.y) as f32 / (b.y - a.y) as f32;
                    meet(a.x as f32 + (b.x - a.x) as f32 * at, p.mix(q, at));
                }
            }
            let [Some((left, from)), Some((right, to))] = ends else {
                continue;
            };
            let start = (left as i32).min(WIDTH as i32 - 1);
            let end = (right as i32).max(start + 1).min(WIDTH as i32);
            let width = (right - left).max(1.0);
            let flat_edge = y == first || y == last - 1;
            for x in start..end {
                let border = x == start || x == end - 1 || flat_edge;
                if wire && !border {
                    continue;
                }
                let at = ((x as f32 - left) / width).clamp(0.0, 1.0);
                let here = from.mix(&to, at);
                let w = 1.0 / here.inv;
                let depth = if by_w { w } else { here.z } as i32;
                let cell = &mut cells[(y - top) as usize * WIDTH + x as usize];
                let near = if p.attr & 1 << 14 != 0 {
                    (depth - cell.depth).abs() <= 0x200
                } else {
                    depth < cell.depth
                };
                let number = (p.attr >> 24 & 63) as u8;
                let shadow = p.attr >> 4 & 3 == 3;
                if shadow && number == 0 {
                    // The mask: where the volume is hidden.
                    cell.stencil |= !near;
                    continue;
                }
                if !near {
                    continue;
                }
                if shadow && (!std::mem::take(&mut cell.stencil) || cell.solid == number) {
                    continue;
                }
                let light = here.color.map(|c| ((c * w + 0.5) as i32).clamp(0, 63));
                let alpha = if wire { 31 } else { p.alpha() as i32 };
                let texel = textured.then(|| {
                    let [s, t] = here.texture.map(|v| (v * w).floor() as i32 >> 4);
                    texture.texel(s, t)
                });
                let (color, alpha) = shade(regs, p.attr >> 4 & 3, light, alpha, texel);
                if alpha <= regs.least_alpha {
                    continue;
                }
                place(regs, p.attr, number, cell, color, alpha, depth, border);
            }
        }
    }
}

/// Combine the vertex color with the texture.
fn shade(
    regs: &Registers,
    mode: u32,
    light: [i32; 3],
    alpha: i32,
    texel: Option<([i32; 3], i32)>,
) -> ([i32; 3], i32) {
    let highlight = regs.control & 2 != 0;
    let (light, add) = if mode == 2 {
        let toon = regs.toon[light[0] as usize >> 1];
        if highlight {
            ([light[0]; 3], toon)
        } else {
            (toon, [0; 3])
        }
    } else {
        (light, [0; 3])
    };
    let (color, alpha) = match texel {
        None => (light, alpha),
        Some((t, a)) if mode & 1 != 0 => (
            std::array::from_fn(|i| match a {
                0 => light[i],
                31 => t[i],
                _ => (t[i] * a + light[i] * (31 - a)) / 32,
            }),
            alpha,
        ),
        Some((t, a)) => (
            std::array::from_fn(|i| ((t[i] + 1) * (light[i] + 1) - 1) / 64),
            ((a + 1) * (alpha + 1) - 1) / 32,
        ),
    };
    (std::array::from_fn(|i| (color[i] + add[i]).min(63)), alpha)
}

#[allow(clippy::too_many_arguments)]
fn place(
    regs: &Registers,
    attr: u32,
    number: u8,
    cell: &mut Cell,
    color: [i32; 3],
    alpha: i32,
    depth: i32,
    border: bool,
) {
    let fog = attr & 0x8000 != 0;
    if alpha == 31 {
        *cell = Cell {
            pixel: Pixel {
                color: color.map(|c| c as u8),
                alpha: 31,
            },
            depth,
            solid: number,
            glass: NO_GLASS,
            fog,
            stencil: cell.stencil,
            edge: border,
        };
        return;
    }
    // A surface does not blend over itself.
    if cell.glass == number {
        return;
    }
    let old = cell.pixel;
    let mix = regs.control & 8 != 0 && old.alpha != 0;
    cell.pixel = Pixel {
        color: std::array::from_fn(|i| {
            if mix {
                ((color[i] * (alpha + 1) + i32::from(old.color[i]) * (31 - alpha)) / 32) as u8
            } else {
                color[i] as u8
            }
        }),
        alpha: old.alpha.max(alpha as u8),
    };
    cell.glass = number;
    cell.fog &= fog;
    if attr & 1 << 11 != 0 {
        cell.depth = depth;
    }
}

fn outline(io: &[u8], cells: &mut [Cell]) {
    let mut marks = vec![];
    for (i, cell) in cells.iter().enumerate() {
        if !cell.edge {
            continue;
        }
        let (x, y) = (i % WIDTH, i / WIDTH);
        let beside = [
            (x > 0).then(|| i - 1),
            (x + 1 < WIDTH).then(|| i + 1),
            (y > 0).then(|| i - WIDTH),
            (y + 1 < HEIGHT).then(|| i + WIDTH),
        ];
        if beside
            .into_iter()
            .flatten()
            .any(|n| cells[n].solid != cell.solid && cell.depth < cells[n].depth)
        {
            let c = half(io, 0x330 + usize::from(cell.solid >> 3) * 2);
            marks.push((i, color(c).map(|c| c as u8)));
        }
    }
    for (i, color) in marks {
        cells[i].pixel.color = color;
    }
}

fn fog(io: &[u8], regs: &Registers, cells: &mut [Cell]) {
    let tint = u32::from(half(io, 0x358)) | u32::from(half(io, 0x35a)) << 16;
    let colors = color(tint as u16);
    let offset = i32::from(half(io, 0x35c) & 0x7fff);
    let step = (0x400 >> (regs.control >> 8 & 15)).max(1);
    let density = |i: i32| i32::from(io[0x360 + i.clamp(0, 31) as usize] & 127);
    for cell in cells.iter_mut().filter(|c| c.fog) {
        // Entry 0 applies up to one step past the offset.
        let past = (cell.depth >> 9) - offset;
        let i = past.div_euclid(step) - 1;
        let part = past.rem_euclid(step);
        let mut amount = (density(i) * (step - part) + density(i + 1) * part) / step;
        if amount >= 127 {
            amount = 128;
        }
        let mix =
            |from: u8, to: i32| ((to * amount + i32::from(from) * (128 - amount)) / 128) as u8;
        cell.pixel.alpha = mix(cell.pixel.alpha, (tint >> 16 & 31) as i32);
        if regs.control & 64 == 0 {
            cell.pixel.color = std::array::from_fn(|k| mix(cell.pixel.color[k], colors[k]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(x: i32, z: i32, alpha: u32, number: u32, color: [i32; 3]) -> Polygon {
        let corner = |dx, y| Corner {
            x: x + dx,
            y,
            fine: [(x + dx) * 16, y * 16],
            z,
            w: 0x1000,
            color,
            texture: [dx * 16, y * 16],
        };
        Polygon {
            attr: alpha << 16 | number << 24,
            corners: vec![corner(0, 0), corner(0, 8), corner(8, 8), corner(8, 0)],
            ..Polygon::default()
        }
    }

    fn io(control: u16) -> Vec<u8> {
        let mut io = vec![0; 8192];
        io[0x60..0x62].copy_from_slice(&control.to_le_bytes());
        io[0x354..0x356].copy_from_slice(&[0xff, 0x7f]);
        io
    }

    #[test]
    fn depth_and_blending() {
        let mut raster = Raster::default();
        let red = quad(0, 100, 31, 1, [63, 0, 0]);
        let blue = quad(4, 200, 31, 2, [0, 0, 63]);
        let green = quad(0, 50, 15, 3, [0, 63, 0]);
        raster.draw(&io(8), &[green, red, blue], 0);
        let row: Vec<_> = [0, 4, 8, 12].map(|x| raster.pixels[x].color).into();
        assert_eq!(row, [[31, 31, 0], [31, 31, 0], [0, 0, 63], [0, 0, 0]]);
        assert_eq!(raster.pixels[8 * WIDTH].alpha, 0);
    }

    #[test]
    fn threads_draw_the_same_picture() {
        let polygons: Vec<_> = (0..200)
            .map(|i| {
                let mut p = quad(
                    i * 7 % 240,
                    500 - i,
                    8 + i as u32 % 24,
                    i as u32 % 63,
                    [i % 64, 40, 9],
                );
                for c in &mut p.corners {
                    c.y = (c.y * (1 + i % 20) + i * 3 % 90).min(192);
                }
                p
            })
            .collect();
        let pictures = [1, 4].map(|threads| {
            let mut raster = Raster {
                threads,
                ..Raster::default()
            };
            raster.draw(&io(8 | 32), &polygons, 0);
            raster.pixels
        });
        assert!(pictures[0] == pictures[1]);
        assert!(pictures[0].iter().filter(|p| p.alpha != 0).count() > 5000);
    }

    #[test]
    fn textures_wrap_flip_and_hide_color_zero() {
        let mut raster = Raster::default();
        // A row of 16-color texels 0, 1, 2, 3 and so on.
        raster.images[..4].copy_from_slice(&[0x10, 0x32, 0x54, 0x76]);
        for i in 0..8 {
            raster.palettes[i * 2] = i as u8;
        }
        let mut p = quad(0, 1, 31, 1, [63; 3]);
        p.texture = 3 << 26 | 1 << 29 | 1 << 16 | 1 << 18;
        for c in &mut p.corners {
            c.texture[0] += 4 * 16;
            c.texture[1] = 0;
        }
        raster.draw(&io(1), &[p], 0);
        let row: Vec<_> = raster.pixels[..8].iter().map(|p| p.color[0] / 2).collect();
        assert_eq!(row, [4, 5, 6, 7, 7, 6, 5, 4]);
        let mut p = quad(0, 1, 31, 1, [63; 3]);
        p.texture = 3 << 26 | 1 << 29;
        raster.draw(&io(1), &[p], 0);
        assert_eq!((raster.pixels[0].alpha, raster.pixels[1].alpha), (0, 31));
    }
}
