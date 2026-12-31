//! Scanline rendering for the two LCD engines.
use crate::{
    accel::Kept,
    drawing::{Now, Scene, Seen},
    frame::Picture,
    machine::Memory,
    raster::{self, Pixel},
    vram::View,
};
use std::sync::Arc;

const WIDTH: usize = 256;
/// Marks a drawn pixel in a layer. Colors use the low 15 bits.
const OPAQUE: u16 = 0x8000;
const NONE: u8 = 0xff;
const OBJ: u8 = 4;
const BACKDROP: u8 = 5;

type Row = [u16; WIDTH];
/// Addresses in video memory, or [`NOWHERE`].
type Places = [u32; WIDTH];

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// A color's part for the screen, 0-255.
fn level(value: u16, brightness: u16) -> u32 {
    let amount = (brightness & 31).min(16);
    let adjusted = match brightness >> 14 {
        1 => value + (31 - value) * amount / 16,
        2 => value - value * amount / 16,
        _ => value,
    };
    u32::from(adjusted) * 255 / 31
}

#[derive(Clone, Copy)]
struct Sprite {
    color: u16,
    /// The priority, or [`NONE`] where nothing is drawn.
    priority: u8,
    /// Zero for an ordinary sprite, 1-16 for a bitmap's alpha, or [`GLASS`].
    alpha: u8,
    window: bool,
}
/// A semi-transparent sprite, which blends by the ordinary factors.
const GLASS: u8 = 0x80;
/// No place in video memory.
const NOWHERE: u32 = u32::MAX;

/// One engine and the views it draws from.
struct Engine<'a> {
    m: Seen<'a>,
    now: &'a Now,
    index: usize,
    regs: &'a [u8],
    control: u32,
    y: usize,
}

/// Affine positions restart and a display capture may begin.
pub fn start_frame(m: &mut Memory) {
    for i in 0..8 {
        m.latch_affine(i >> 2, i >> 1 & 1, i & 1);
    }
    m.capturing = m.io[0][0x67] & 128 != 0;
}

/// A line of a screen: its pixels, and the finer ones if there are any.
pub struct Line<'a> {
    pixels: &'a mut [u32],
    fine: &'a mut [u32],
    scale: usize,
}

/// Which screen an engine's picture is on.
fn screen(io: &[u8], index: usize) -> usize {
    index ^ usize::from(io[0x305] & 128 == 0)
}

/// Where these lines go, for engines A and B. They are in order.
pub fn rows<'a, 'b>(
    picture: &'a mut Picture,
    lines: &'b [(usize, Box<Now>)],
) -> impl Iterator<Item = (usize, &'b Now, [Line<'a>; 2])> + use<'a, 'b> {
    let scale = picture.scale;
    let size = match scale {
        0 | 1 => 0,
        _ => WIDTH * scale * scale,
    };
    let (top, touch) = picture.pixels.split_at_mut(WIDTH * 192);
    let fine = Arc::get_mut(&mut picture.fine).map_or(&mut [][..], |fine| fine);
    let fine = &mut fine[..size * 384];
    let (fine_top, fine_touch) = fine.split_at_mut(size * 192);
    let mut screens = [(top, fine_top), (touch, fine_touch)];
    let mut at = 0;
    lines.iter().map(move |(y, now)| {
        let mut both = screens.each_mut().map(|(pixels, fine)| {
            // Past the lines that are not asked for.
            let next = |rest: &mut &'a mut [u32], size: usize| {
                let (_, from) = std::mem::take(rest).split_at_mut((y - at) * size);
                let (line, after) = from.split_at_mut(size);
                *rest = after;
                line
            };
            Line {
                pixels: next(pixels, WIDTH),
                fine: next(fine, size),
                scale,
            }
        });
        at = y + 1;
        if screen(&now.io, 0) == 1 {
            both.reverse();
        }
        (*y, &**now, both)
    })
}

/// Draw a line of both screens at once, and capture engine A's.
pub fn line(m: &mut Scene, picture: &mut Picture, y: usize) {
    let lines = [(y, std::mem::take(&mut m.now))];
    let (_, now, [a, b]) = rows(picture, &lines).next().unwrap();
    let captured = show(m.seen(), now, 0, y, a, m.capturing);
    if let Some((colors, dots)) = captured {
        m.capture(now, &colors, &dots, y);
    }
    show(m.seen(), now, 1, y, b, false);
    [(_, m.now)] = lines;
}

/// Draw a line of one engine. For a capture it gives engine A's colors, and the
/// finer ones if there are any.
pub fn show(
    m: Seen,
    now: &Now,
    index: usize,
    y: usize,
    to: Line,
    capture: bool,
) -> Option<(Row, Vec<u16>)> {
    let io = &now.io;
    let regs = &io[index * 4096..];
    let engine = Engine {
        m,
        now,
        index,
        regs,
        control: u32::from_le_bytes(regs[..4].try_into().unwrap()),
        y,
    };
    let mode = regs[2] & if index == 0 { 3 } else { 1 };
    let brightness = word(regs, 0x6c);
    let scale = to.scale;
    let levels: [u32; 32] = std::array::from_fn(|v| level(v as u16, brightness));
    let part = |c: u16, shift: u32| levels[usize::from(c >> shift & 31)];
    let show = |c: u16| part(c, 0) << 16 | part(c, 5) << 8 | part(c, 10);
    // The same for a color of the 3D picture.
    let solid: [[u32; 64]; 3] =
        [16, 8, 0].map(|shift| std::array::from_fn(|v| levels[v / 2] << shift));
    let paint = |c: [u8; 3]| {
        let [r, g, b] = [0, 1, 2].map(|i| solid[i][usize::from(c[i] & 63)]);
        r | g | b
    };
    let mut colors = [0; WIDTH];
    let mixer = (mode == 1 || capture).then(|| engine.mixer());
    if let Some(mixer) = &mixer {
        engine.compose(mixer, &mut colors);
    }
    let row = to.pixels;
    match mode {
        0 => row.fill(0xffffff),
        1 => {
            for (pixel, color) in row.iter_mut().zip(colors) {
                *pixel = show(color);
            }
        }
        2 => {
            let bank = usize::from(regs[2] >> 2 & 3);
            for (x, pixel) in row.iter_mut().enumerate() {
                let at = bank * 0x20000 + (y * WIDTH + x) * 2;
                let color = m.maps[View::Lcdc as usize].read16(m.vram, at);
                *pixel = show(color);
            }
        }
        _ => {
            for (pixel, &color) in row.iter_mut().zip(now.sent.iter()) {
                *pixel = show(color);
            }
        }
    }
    if scale > 1 {
        let out = to.fine;
        match (&mixer, mode) {
            (Some(mixer), 1) if mixer.has_3d || m.kept.is_some() => {
                engine.compose_finer(mixer, scale, out, show, paint)
            }
            (_, 2) if m.kept.is_some() => {
                let bank = usize::from(regs[2] >> 2 & 3);
                let map = &m.maps[View::Lcdc as usize];
                let places = std::array::from_fn(|x| {
                    let at = bank * 0x20000 + (y * WIDTH + x) * 2;
                    let color = map.read16(m.vram, at);
                    match m.find(place(map, at), color) {
                        Some(dots) => Place::Kept(dots, 0, true),
                        None => Place::Flat(show(color)),
                    }
                });
                fill_finer(&places, scale, out, &[], show, paint, |_, _, _| 0);
            }
            _ => {
                let places = std::array::from_fn(|x| Place::Flat(row[x]));
                fill_finer(&places, scale, out, &[], show, paint, |_, _, _| 0);
            }
        }
    }
    capture.then(|| {
        let mut dots = vec![];
        if let (Some(fine), Some(mixer)) = (m.fine, &mixer) {
            let (s, wide) = (scale, WIDTH * scale);
            dots.resize(wide * s, 0);
            if io[0x67] & 1 != 0 {
                let line = &fine[y * s * wide..];
                let packed = line.iter().map(|p| pack(p.color));
                dots.iter_mut().zip(packed).for_each(|(to, c)| *to = c);
            } else {
                engine.compose_finer(mixer, s, &mut dots, |c| c, pack);
            }
        }
        (colors, dots)
    })
}

/// What a pixel of the finer picture is made of.
enum Place<'a, T> {
    Flat(T),
    /// The 3D pixel, what shows without it, and whether solid dots show as
    /// they are.
    Front(usize, T, bool),
    /// A captured picture's dots, in this layer, and whether they show as they
    /// are.
    Kept(&'a [u16], u8, bool),
}

/// Draw the `s` rows of a line. `line` is the 3D picture's part, `paint` shows
/// a color of it, and `mixed` gives the color at a pixel with this one in a
/// layer.
#[inline(always)]
fn fill_finer<T: Copy>(
    places: &[Place<T>; WIDTH],
    s: usize,
    out: &mut [T],
    line: &[Pixel],
    show: impl Fn(u16) -> T,
    paint: impl Fn([u8; 3]) -> T,
    mixed: impl Fn(usize, u8, (u16, u8)) -> u16,
) {
    let wide = WIDTH * s;
    if places.iter().all(|p| matches!(p, Place::Flat(_))) {
        // One row, and the others are the same.
        let (first, others) = out.split_at_mut(wide);
        for (to, place) in first.chunks_exact_mut(s).zip(places) {
            if let Place::Flat(color) = *place {
                to.fill(color);
            }
        }
        for row in others.chunks_exact_mut(wide) {
            row.copy_from_slice(first);
        }
        return;
    }
    for (dy, row) in out.chunks_exact_mut(wide).enumerate() {
        for ((x, to), place) in row.chunks_exact_mut(s).enumerate().zip(places) {
            match *place {
                Place::Flat(color) => to.fill(color),
                Place::Front(at, bare, as_is) => {
                    for (to, p) in to.iter_mut().zip(&line[dy * wide + at * s..][..s]) {
                        *to = match p.alpha {
                            0 => bare,
                            31 if as_is => paint(p.color),
                            alpha => show(mixed(x, 0, (pack(p.color), alpha))),
                        };
                    }
                }
                Place::Kept(dots, layer, as_is) => {
                    for (to, &c) in to.iter_mut().zip(&dots[dy * s..][..s]) {
                        *to = show(if as_is {
                            c & 0x7fff
                        } else {
                            mixed(x, layer, (c, 0))
                        });
                    }
                }
            }
        }
    }
}

/// Affine positions move on, and a display capture ends with the last line.
pub fn end_line(m: &mut Memory, y: usize) {
    for (engine, layers) in m.affine.iter_mut().enumerate() {
        for (layer, at) in layers.iter_mut().enumerate() {
            let step = engine * 4096 + 0x22 + layer * 16;
            for (axis, v) in at.iter_mut().enumerate() {
                *v += i32::from(word(&m.io[0][..], step + axis * 4) as i16);
            }
        }
    }
    if y == 191 && m.capturing {
        m.io[0][0x67] &= 127;
        m.capturing = false;
    }
}

impl<'a> Seen<'a> {
    /// The finer dots of what a layer has from video memory.
    fn find(self, from: u32, color: u16) -> Option<&'a [u16]> {
        self.kept?.find(from as usize, color)
    }
}

impl Scene {
    /// Display capture: engine A's picture into a bank of video memory.
    /// `dots` are the finer version, if there is one.
    fn capture(&mut self, now: &Now, colors: &Row, dots: &[u16], y: usize) {
        let control = u32::from_le_bytes(now.io[0x64..0x68].try_into().unwrap());
        let (width, height) =
            [(128, 128), (256, 64), (256, 128), (256, 192)][control as usize >> 20 & 3];
        if y < height {
            let to = control as usize >> 16 & 3;
            let write = (control as usize >> 18 & 3) * 0x8000 + y * width * 2;
            let from = usize::from(now.io[2] >> 2 & 3);
            // The read offset is ignored while a bank is on display.
            let offset = if now.io[2] & 3 == 2 {
                0
            } else {
                control as usize >> 26 & 3
            };
            let read = offset * 0x8000 + y * 512;
            let (eva, evb) = ((control & 31).min(16), (control >> 8 & 31).min(16));
            let writable = now.io[0x240 + to] & 0x87 == 0x80;
            // Mixed with another picture, or narrow, it stays as it is.
            let scale = self.fine.as_ref().map_or(1, |f| f.scale);
            if !dots.is_empty() && control >> 29 & 3 == 0 && width == WIDTH {
                self.kept.get_or_insert_with(|| Kept::new(scale));
            }
            let mut kept = self.kept.as_mut();
            if dots.is_empty() || control >> 29 & 3 != 0 || width != WIDTH {
                kept = None;
            }
            for (x, &color) in colors.iter().enumerate().take(width) {
                let a = if control & 1 << 24 != 0 {
                    let p = self.raster.pixels[y * WIDTH + x];
                    pack(p.color) | if p.alpha != 0 { OPAQUE } else { 0 }
                } else {
                    color | OPAQUE
                };
                let b = if control & 1 << 25 != 0 {
                    now.sent[x]
                } else {
                    word(&self.vram, from * 0x20000 + (read + x * 2) % 0x20000)
                };
                let out = match control >> 29 & 3 {
                    0 => a,
                    1 => b,
                    _ => {
                        let on = |c: u16, e: u32| if c & OPAQUE != 0 { e } else { 0 };
                        let (ea, eb) = (on(a, eva), on(b, evb));
                        mix(a, b, ea, eb) | if ea + eb != 0 { OPAQUE } else { 0 }
                    }
                };
                if writable {
                    let at = to * 0x20000 + (write + x * 2) % 0x20000;
                    self.vram[at..at + 2].copy_from_slice(&out.to_le_bytes());
                    self.captured.push((at as u32, out));
                    if let Some(kept) = &mut kept {
                        let rows = dots.chunks_exact(WIDTH * scale);
                        let block = rows.flat_map(|row| &row[x * scale..][..scale]);
                        kept.keep(at, out, block.copied());
                    }
                }
            }
        }
    }
}

fn place(map: &crate::vram::Map, at: usize) -> u32 {
    map.offsets(at).next().map_or(NOWHERE, |at| at as u32)
}

fn pack(c: [u8; 3]) -> u16 {
    u16::from(c[0] >> 1) | u16::from(c[1] >> 1) << 5 | u16::from(c[2] >> 1) << 10
}

/// `a * ea + b * eb`, in sixteenths.
fn mix(a: u16, b: u16, ea: u32, eb: u32) -> u16 {
    [0, 5, 10].into_iter().fold(0, |out, shift| {
        let channel = |c: u16| u32::from(c >> shift & 31);
        out | (((channel(a) * ea + channel(b) * eb) / 16).min(31) as u16) << shift
    })
}

/// A line's layers, and how they are put together.
struct Mixer {
    windows: [u8; WIDTH],
    sprites: [Sprite; WIDTH],
    sprite_places: Option<Box<Places>>,
    layers: [Row; 4],
    /// Priorities and layers, from the front to the back.
    order: Vec<(u8, usize)>,
    backdrop: u16,
    /// The register that has the effect and what it applies to.
    targets: u16,
    eva: u32,
    evb: u32,
    evy: u32,
    has_3d: bool,
}

/// The nearest layer at each pixel, and the one after it.
struct Nearest {
    colors: [Row; 2],
    /// Which they are, and their priorities in the high bytes.
    about: [Row; 2],
}

impl Mixer {
    /// The two nearest layers at each pixel. It takes the same steps for every
    /// pixel, for the processor to do many at once.
    fn nearest(&self) -> Nearest {
        let mut n = Nearest {
            colors: [[self.backdrop; WIDTH]; 2],
            about: [[u16::MAX - 0xff + u16::from(BACKDROP); WIDTH]; 2],
        };
        let windows = self.windows.map(u16::from);
        let [top, under] = &mut n.colors;
        let [first, second] = &mut n.about;
        for &(priority, layer) in self.order.iter().rev() {
            let about = u16::from(priority) << 8 | layer as u16;
            for x in 0..WIDTH {
                let color = self.layers[layer][x];
                // All ones where the layer is there.
                let on = ((color >> 15) & (windows[x] >> layer)).wrapping_neg();
                let pick = |new: u16, old: u16| new & on | old & !on;
                under[x] = pick(top[x], under[x]);
                top[x] = pick(color & 0x7fff, top[x]);
                second[x] = pick(first[x], second[x]);
                first[x] = pick(about, first[x]);
            }
        }
        for (x, sprite) in self.sprites.iter().enumerate() {
            // The priority of one that is not there is behind everything.
            if sprite.priority == NONE || self.windows[x] & 16 == 0 {
                continue;
            }
            let color = sprite.color & 0x7fff;
            let priority = u16::from(sprite.priority);
            if priority <= first[x] >> 8 {
                (under[x], second[x]) = (top[x], first[x]);
                (top[x], first[x]) = (color, OBJ.into());
            } else if priority <= second[x] >> 8 {
                (under[x], second[x]) = (color, OBJ.into());
            }
        }
        n
    }

    /// The color at `x`, with this color in one of the layers and this alpha
    /// for 3D, whether the nearest layer shows as it is where it is solid, and
    /// which layer that is.
    #[inline(always)]
    fn at(&self, x: usize, given: u8, (new, alpha): (u16, u8)) -> (u16, bool, u8) {
        let shown = self.windows[x];
        let sprite = &self.sprites[x];
        let sprite_color = if given == OBJ { new } else { sprite.color };
        // The two nearest layers here.
        let mut found = [(self.backdrop, BACKDROP); 2];
        let mut count = 0;
        let mut sprite_left = sprite.priority != NONE && shown & 16 != 0;
        for &(priority, layer) in &self.order {
            if sprite_left && sprite.priority <= priority {
                found[count] = (sprite_color & 0x7fff, OBJ);
                count += 1;
                sprite_left = false;
                if count == 2 {
                    break;
                }
            }
            let color = if layer == usize::from(given) {
                new
            } else {
                self.layers[layer][x]
            };
            if color & OPAQUE != 0 && shown >> layer & 1 != 0 {
                found[count] = (color & 0x7fff, layer as u8);
                count += 1;
                if count == 2 {
                    break;
                }
            }
        }
        if sprite_left && count < 2 {
            found[count] = (sprite_color & 0x7fff, OBJ);
        }
        self.blend(x, found, alpha)
    }

    /// Put the two nearest layers together. The results are those of
    /// [`Self::at`].
    #[inline(always)]
    fn blend(&self, x: usize, found: [(u16, u8); 2], alpha: u8) -> (u16, bool, u8) {
        let sprite = &self.sprites[x];
        let [(top, layer), (under, beneath)] = found;
        // Behind the backdrop is nothing.
        let second = self.targets >> (8 + beneath) & 1 != 0 && layer != BACKDROP;
        let first = self.targets >> layer & 1 != 0;
        let effects = self.windows[x] & 32 != 0;
        let color = if layer == OBJ && sprite.alpha != 0 && second {
            let (a, b) = match sprite.alpha {
                GLASS => (self.eva, self.evb),
                alpha => (u32::from(alpha), 16 - u32::from(alpha)),
            };
            mix(top, under, a, b)
        } else if layer == 0 && self.has_3d && second {
            let alpha = u32::from(alpha) + 1;
            [0, 5, 10].into_iter().fold(0, |out, shift| {
                let channel = |c: u16| u32::from(c >> shift & 31);
                let v = (channel(top) * alpha + channel(under) * (32 - alpha)) / 32;
                out | (v as u16) << shift
            })
        } else if !effects || !first {
            top
        } else {
            match self.targets >> 6 & 3 {
                1 if second => mix(top, under, self.eva, self.evb),
                2 => mix(top, 0x7fff, 16 - self.evy, self.evy),
                3 => mix(top, 0, 16 - self.evy, 0),
                _ => top,
            }
        };
        let as_is = match layer {
            0 if self.has_3d && second => true,
            OBJ if sprite.alpha != 0 && second => false,
            _ => !(effects && first),
        };
        (color, as_is, layer)
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Affine,
    Extended,
    Large,
    Picture3d,
}

impl Engine<'_> {
    /// Draw the line's layers.
    #[inline]
    fn mixer(&self) -> Box<Mixer> {
        let mut sprites = [Sprite {
            color: 0,
            priority: NONE,
            alpha: 0,
            window: false,
        }; WIDTH];
        // Only for what has been kept.
        let mut places = self.m.kept.as_ref().map(|_| Box::new([NOWHERE; WIDTH]));
        if self.regs[1] & 16 != 0 {
            self.sprites(&mut sprites, places.as_deref_mut());
        }
        let mut layers = [[0; WIDTH]; 4];
        let mut order = vec![];
        for priority in 0..4 {
            for layer in 0..4 {
                if self.regs[1] >> layer & 1 != 0
                    && self.regs[8 + layer * 2] & 3 == priority
                    && let Some(kind) = self.kind(layer)
                {
                    self.background(layer, kind, &mut layers[layer]);
                    order.push((priority, layer));
                }
            }
        }
        let factors = word(self.regs, 0x52);
        let factor = |v: u16| u32::from(v & 31).min(16);
        Box::new(Mixer {
            windows: self.windows(&sprites),
            sprites,
            sprite_places: places,
            layers,
            order,
            backdrop: word(self.m.palette, self.index * 1024) & 0x7fff,
            targets: word(self.regs, 0x50),
            eva: factor(factors),
            evb: factor(factors >> 8),
            evy: factor(self.regs[0x54].into()),
            has_3d: matches!(self.kind(0), Some(Kind::Picture3d)),
        })
    }

    fn compose(&self, mixer: &Mixer, out: &mut Row) {
        let scroll = usize::from(word(self.regs, 0x10));
        let raster = &self.m.raster.pixels[self.y * WIDTH..][..WIDTH];
        // The layers that anything may be done to.
        let changed = match mixer.targets >> 6 & 3 {
            0 => 0,
            _ => mixer.targets & 63,
        };
        let nearest = mixer.nearest();
        *out = nearest.colors[0];
        for (x, to) in out.iter_mut().enumerate() {
            let layer = nearest.about[0][x] as u8;
            let alpha = match layer {
                0 if mixer.has_3d => raster[(x + scroll) & 255].alpha,
                _ => 31,
            };
            let glass = layer == OBJ && mixer.sprites[x].alpha != 0;
            if glass || alpha != 31 || changed >> layer & 1 != 0 {
                let found = [0, 1].map(|i| (nearest.colors[i][x], nearest.about[i][x] as u8));
                *to = mixer.blend(x, found, alpha).0;
            }
        }
    }

    /// The line again, `s` times finer where there is something finer.
    fn compose_finer<T: Copy>(
        &self,
        mixer: &Mixer,
        s: usize,
        out: &mut [T],
        show: impl Fn(u16) -> T,
        paint: impl Fn([u8; 3]) -> T,
    ) {
        let scroll = usize::from(word(self.regs, 0x10));
        // A mosaic hides what is finer.
        let mosaic = |layer: usize| self.regs[8 + layer * 2] & 64 != 0;
        let front = mixer.has_3d && !mosaic(0) && mixer.order.iter().any(|&(_, layer)| layer == 0);
        let kept = self.m.kept.is_some();
        let from = [2, 3].map(|layer| {
            let mut from = [NOWHERE; WIDTH];
            if kept && !mosaic(layer) {
                self.bitmap_places(layer, &mut from);
            }
            from
        });
        let line = match self.m.fine {
            Some(fine) => &fine[self.y * s * s * WIDTH..][..WIDTH * s * s],
            None => &[],
        };
        let places: [Place<T>; WIDTH] = std::array::from_fn(|x| {
            let at = (x + scroll) & 511;
            if front && at < WIDTH {
                let (color, as_is, layer) = mixer.at(x, 0, (OPAQUE, 31));
                let glass = layer == OBJ && mixer.sprites[x].alpha != 0;
                if as_is && layer != 0 && !glass {
                    // Hidden. What is right behind matters to glass alone.
                    return Place::Flat(show(color));
                }
                // What is behind matters only where a dot is not solid.
                let mut rows = line.chunks_exact(WIDTH * s);
                let solid =
                    as_is && rows.all(|row| row[at * s..][..s].iter().all(|p| p.alpha == 31));
                let bare = show(if solid { 0 } else { mixer.at(x, 0, (0, 0)).0 });
                return Place::Front(at, bare, as_is && layer == 0);
            }
            let alpha = if mixer.has_3d {
                self.m.raster.pixels[self.y * WIDTH + at % WIDTH].alpha
            } else {
                0
            };
            let (color, as_is, layer) = mixer.at(x, 0, (mixer.layers[0][x], alpha));
            let there = match layer {
                OBJ => {
                    let places = mixer.sprite_places.as_ref();
                    (places.map_or(NOWHERE, |p| p[x]), mixer.sprites[x].color)
                }
                2 | 3 => {
                    let layer = usize::from(layer);
                    (from[layer - 2][x], mixer.layers[layer][x])
                }
                _ => (NOWHERE, 0),
            };
            match self.m.find(there.0, there.1) {
                Some(dots) => Place::Kept(dots, layer, as_is),
                None => Place::Flat(show(color)),
            }
        });
        fill_finer(
            &places,
            s,
            out,
            line,
            show,
            paint,
            |x, layer, (color, alpha)| mixer.at(x, layer, (color | OPAQUE, alpha)).0,
        );
    }

    /// Where a layer that is a direct color bitmap has its pixels in video
    /// memory. It follows [`Self::affine`].
    fn bitmap_places(&self, layer: usize, out: &mut Places) {
        let control = word(self.regs, 8 + layer * 2);
        if !matches!(self.kind(layer), Some(Kind::Extended)) || control & 132 != 132 {
            return;
        }
        let map = self.view(View::BgA, View::BgB);
        let (width, height) =
            [(128, 128), (256, 256), (512, 256), (512, 512)][usize::from(control >> 14)];
        let step = [0, 4].map(|at| i32::from(word(self.regs, 0x20 + (layer - 2) * 16 + at) as i16));
        let [mut u, mut v] = self.now.affine[self.index][layer - 2];
        for to in out {
            let (mut x, mut y) = (u >> 8, v >> 8);
            u = u.wrapping_add(step[0]);
            v = v.wrapping_add(step[1]);
            if control & 0x2000 != 0 {
                x &= width - 1;
                y &= height - 1;
            } else if !(0..width).contains(&x) || !(0..height).contains(&y) {
                continue;
            }
            let pictures = usize::from(control >> 8 & 31) * 0x4000;
            *to = place(map, pictures + (y * width + x) as usize * 2);
        }
    }

    /// Which layers show at each pixel, with bit 5 for color effects.
    fn windows(&self, sprites: &[Sprite; WIDTH]) -> [u8; WIDTH] {
        let on = self.regs[1] >> 5;
        if on == 0 {
            return [63; WIDTH];
        }
        let mut out = [self.regs[0x4a]; WIDTH];
        if on & 4 != 0 {
            for (shown, sprite) in out.iter_mut().zip(sprites) {
                if sprite.window {
                    *shown = self.regs[0x4b];
                }
            }
        }
        for i in [1, 0] {
            let inside = |v: usize, first: u8, end: u8| {
                let (first, end) = (usize::from(first), usize::from(end));
                if first <= end {
                    (first..end).contains(&v)
                } else {
                    v >= first || v < end
                }
            };
            let (h, v) = (0x40 + i * 2, 0x44 + i * 2);
            if on >> i & 1 == 0 || !inside(self.y, self.regs[v + 1], self.regs[v]) {
                continue;
            }
            for (x, shown) in out.iter_mut().enumerate() {
                if inside(x, self.regs[h + 1], self.regs[h]) {
                    *shown = self.regs[0x48 + i];
                }
            }
        }
        out
    }

    fn kind(&self, layer: usize) -> Option<Kind> {
        let mode = self.control & 7;
        if layer == 0 && self.index == 0 && self.control & 8 != 0 {
            return Some(Kind::Picture3d);
        }
        match (layer, mode) {
            (0, 6) | (_, 7) => None,
            (2, 6) => (self.index == 0).then_some(Kind::Large),
            (_, 6) => None,
            (0 | 1, _) => Some(Kind::Text),
            (2, 0 | 1 | 3) | (3, 0) => Some(Kind::Text),
            (2, 2 | 4) | (3, 1 | 2) => Some(Kind::Affine),
            _ => Some(Kind::Extended),
        }
    }

    fn background(&self, layer: usize, kind: Kind, out: &mut Row) {
        let control = word(self.regs, 8 + layer * 2);
        match kind {
            Kind::Text => self.text(layer, control, out),
            Kind::Picture3d => {
                let scroll = usize::from(word(self.regs, 0x10));
                for (x, to) in out.iter_mut().enumerate() {
                    // The picture is 512 wide, and its right half is empty.
                    let at = (x + scroll) & 511;
                    if at < raster::WIDTH {
                        let p = self.m.raster.pixels[self.y * WIDTH + at];
                        if p.alpha != 0 {
                            *to = pack(p.color) | OPAQUE;
                        }
                    }
                }
            }
            _ => self.affine(layer, kind, control, out),
        }
        if control & 64 != 0 {
            let across = usize::from(self.regs[0x4c] & 15) + 1;
            for x in 0..WIDTH {
                out[x] = out[x - x % across];
            }
        }
    }

    fn view(&self, a: View, b: View) -> &crate::vram::Map {
        &self.m.maps[if self.index == 0 { a } else { b } as usize]
    }

    /// The high parts of a background's tile and map addresses.
    fn bases(&self) -> (usize, usize) {
        if self.index != 0 {
            return (0, 0);
        }
        let c = self.control as usize;
        ((c >> 24 & 7) * 0x10000, (c >> 27 & 7) * 0x10000)
    }

    fn color(&self, index: usize) -> u16 {
        word(self.m.palette, self.index * 1024 + index * 2) | OPAQUE
    }

    /// A 256-color entry, from an extended palette if they are on.
    fn deep_color(&self, slot: usize, bank: usize, index: usize) -> u16 {
        if self.control & 1 << 30 == 0 {
            return self.color(index);
        }
        let map = self.view(View::BgPalA, View::BgPalB);
        map.read16(self.m.vram, slot * 0x2000 + bank * 512 + index * 2) | OPAQUE
    }

    fn text(&self, layer: usize, control: u16, out: &mut Row) {
        let map = self.view(View::BgA, View::BgB);
        let vram = self.m.vram;
        let (tiles, screens) = self.bases();
        let tiles = tiles + usize::from(control >> 2 & 15) * 0x4000;
        let screens = screens + usize::from(control >> 8 & 31) * 0x800;
        let width = if control & 0x4000 != 0 { 512 } else { 256 };
        let height = if control & 0x8000 != 0 { 512 } else { 256 };
        let deep = control & 128 != 0;
        let slot = layer
            + if layer < 2 && control & 0x2000 != 0 {
                2
            } else {
                0
            };
        let scroll = |axis: usize| usize::from(word(self.regs, 0x10 + layer * 4 + axis) & 511);
        let mut y = self.y;
        if control & 64 != 0 {
            y -= y % (usize::from(self.regs[0x4c] >> 4) + 1);
        }
        let sy = (y + scroll(2)) % height;
        let mut tile = 0;
        let mut row = [0; 8];
        for (x, to) in out.iter_mut().enumerate() {
            let sx = (x + scroll(0)) % width;
            if x == 0 || sx % 8 == 0 {
                let block = sy / 256 * (width / 256) + sx / 256;
                let at = screens + block * 2048 + (((sy / 8) & 31) * 32 + ((sx / 8) & 31)) * 2;
                tile = usize::from(map.read16(vram, at));
                let py = (sy % 8) ^ if tile & 2048 != 0 { 7 } else { 0 };
                let size = if deep { 8 } else { 4 };
                let at = tiles + (tile & 1023) * size * 8 + py * size;
                for i in 0..4 {
                    let pair = if deep || i < 2 {
                        map.read16(vram, at + i * 2)
                    } else {
                        0
                    };
                    row[i * 2..i * 2 + 2].copy_from_slice(&pair.to_le_bytes());
                }
            }
            let px = (sx % 8) ^ if tile & 1024 != 0 { 7 } else { 0 };
            if deep {
                if row[px] != 0 {
                    *to = self.deep_color(slot, tile >> 12, usize::from(row[px]));
                }
            } else {
                let value = usize::from(row[px / 2] >> (px % 2 * 4) & 15);
                if value != 0 {
                    *to = self.color((tile >> 12) * 16 + value);
                }
            }
        }
    }

    fn affine(&self, layer: usize, kind: Kind, control: u16, out: &mut Row) {
        let map = self.view(View::BgA, View::BgB);
        let vram = self.m.vram;
        let size = usize::from(control >> 14);
        let (tiles, screens) = self.bases();
        let tiles = tiles + usize::from(control >> 2 & 15) * 0x4000;
        let screens = screens + usize::from(control >> 8 & 31) * 0x800;
        let pictures = usize::from(control >> 8 & 31) * 0x4000;
        let bitmap = matches!(kind, Kind::Extended) && control & 128 != 0;
        let (width, height) = match kind {
            Kind::Large if size & 1 != 0 => (1024, 512),
            Kind::Large => (512, 1024),
            _ if bitmap => [(128, 128), (256, 256), (512, 256), (512, 512)][size],
            _ => (128 << size, 128 << size),
        };
        let regs = 0x20 + (layer - 2) * 16;
        let step = [0, 4].map(|at| i32::from(word(self.regs, regs + at) as i16));
        let mut start = self.now.affine[self.index][layer - 2];
        if control & 64 != 0 {
            // Back to the first line of the block.
            let back = (self.y % (usize::from(self.regs[0x4c] >> 4) + 1)) as i32;
            for (axis, v) in start.iter_mut().enumerate() {
                *v -= back * i32::from(word(self.regs, regs + 2 + axis * 4) as i16);
            }
        }
        let [mut u, mut v] = start;
        for to in out.iter_mut() {
            let (mut x, mut y) = (u >> 8, v >> 8);
            u = u.wrapping_add(step[0]);
            v = v.wrapping_add(step[1]);
            if control & 0x2000 != 0 {
                x &= width - 1;
                y &= height - 1;
            } else if !(0..width).contains(&x) || !(0..height).contains(&y) {
                continue;
            }
            let (x, y) = (x as usize, y as usize);
            let flat = y * width as usize + x;
            if matches!(kind, Kind::Large) {
                let value = map.read(vram, flat);
                if value != 0 {
                    *to = self.color(usize::from(value));
                }
                continue;
            }
            if bitmap {
                if control & 4 != 0 {
                    // Direct color, with its own opaque bit.
                    let color = map.read16(vram, pictures + flat * 2);
                    if color & OPAQUE != 0 {
                        *to = color;
                    }
                } else {
                    let value = map.read(vram, pictures + flat);
                    if value != 0 {
                        *to = self.color(usize::from(value));
                    }
                }
                continue;
            }
            let entry = y / 8 * (width as usize / 8) + x / 8;
            let (tile, bank, x, y) = if matches!(kind, Kind::Extended) {
                let tile = usize::from(map.read16(vram, screens + entry * 2));
                let flip = |bit: usize| if tile & bit != 0 { 7 } else { 0 };
                (tile & 1023, tile >> 12, x ^ flip(1024), y ^ flip(2048))
            } else {
                (usize::from(map.read(vram, screens + entry)), 0, x, y)
            };
            let value = usize::from(map.read(vram, tiles + tile * 64 + y % 8 * 8 + x % 8));
            if value != 0 {
                *to = if matches!(kind, Kind::Extended) {
                    self.deep_color(layer, bank, value)
                } else {
                    self.color(value)
                };
            }
        }
    }

    /// Lower sprite numbers win where two have the same priority.
    /// `places` gets where bitmaps have their pixels in video memory.
    fn sprites(&self, out: &mut [Sprite; WIDTH], mut places: Option<&mut Places>) {
        const SIZE: [[(i32, i32); 4]; 3] = [
            [(8, 8), (16, 16), (32, 32), (64, 64)],
            [(16, 8), (32, 8), (32, 16), (64, 32)],
            [(8, 16), (8, 32), (16, 32), (32, 64)],
        ];
        let oam = &self.m.oam[self.index * 1024..][..1024];
        let map = self.view(View::ObjA, View::ObjB);
        let extended = self.view(View::ObjPalA, View::ObjPalB);
        let vram = self.m.vram;
        let linear = self.control & 16 != 0;
        for entry in oam.as_chunks::<8>().0 {
            let [attr0, attr1, attr2] = [0, 2, 4].map(|at| word(entry, at));
            let affine = attr0 & 0x100 != 0;
            if !affine && attr0 & 0x200 != 0 {
                continue;
            }
            let Some(sizes) = SIZE.get(usize::from(attr0 >> 14)) else {
                continue;
            };
            let (width, height) = sizes[usize::from(attr1 >> 14)];
            let double = i32::from(affine && attr0 & 0x200 != 0);
            let (across, down) = (width << double, height << double);
            // The size of a mosaic's blocks, which start at the screen's corner.
            let mosaic = match attr0 & 0x1000 {
                0 => [1; 2],
                _ => [self.regs[0x4d] & 15, self.regs[0x4d] >> 4].map(|n| i32::from(n) + 1),
            };
            let y = self.y as i32;
            let sy = (y - y % mosaic[1] - i32::from(attr0 & 255)) & 255;
            if sy >= down {
                continue;
            }
            let left = i32::from(attr1 << 7) >> 7;
            let left = if left >= 256 { left - 512 } else { left };
            let matrix = if affine {
                let group = usize::from(attr1 >> 9 & 31) * 32;
                [6, 14, 22, 30].map(|at| i32::from(word(oam, group + at) as i16))
            } else {
                [256, 0, 0, 256]
            };
            let style = attr0 >> 10 & 3;
            let deep = attr0 & 0x2000 != 0;
            let name = usize::from(attr2 & 1023);
            let bank = usize::from(attr2 >> 12);
            let priority = (attr2 >> 10 & 3) as u8;
            if style == 3 && bank == 0 {
                continue;
            }
            for sx in left.max(0)..(left + across).min(WIDTH as i32) {
                let cell = &mut out[sx as usize];
                if style != 2 && cell.priority <= priority {
                    continue;
                }
                let (dx, dy) = ((sx - sx % mosaic[0] - left).max(0), sy);
                let (px, py) = if affine {
                    let (cx, cy) = (dx - across / 2, dy - down / 2);
                    (
                        ((matrix[0] * cx + matrix[1] * cy) >> 8) + width / 2,
                        ((matrix[2] * cx + matrix[3] * cy) >> 8) + height / 2,
                    )
                } else {
                    let flip = |bit: u16, v: i32, size: i32| {
                        if attr1 & bit != 0 { size - 1 - v } else { v }
                    };
                    (flip(0x1000, dx, width), flip(0x2000, dy, height))
                };
                if !(0..width).contains(&px) || !(0..height).contains(&py) {
                    continue;
                }
                let (px, py, width) = (px as usize, py as usize, width as usize);
                let mut color = 0;
                let mut from = NOWHERE;
                if style == 3 {
                    let (base, stride) = if self.control & 64 != 0 {
                        let unit = 128 << (self.control >> 22 & 1);
                        (name * unit, width * 2)
                    } else if self.control & 32 != 0 {
                        ((name & 31) * 16 + (name & !31) * 128, 512)
                    } else {
                        ((name & 15) * 16 + (name & !15) * 128, 256)
                    };
                    let at = base + py * stride + px * 2;
                    let value = map.read16(vram, at);
                    if value & OPAQUE != 0 {
                        color = value;
                        // A mosaic hides what is finer.
                        if places.is_some() && mosaic == [1; 2] {
                            from = place(map, at);
                        }
                    }
                } else {
                    let bytes = if deep { 64 } else { 32 };
                    let (base, stride) = if linear {
                        let unit = 5 + (self.control >> 20 & 3);
                        (name << unit, width / 8 * bytes)
                    } else {
                        (if deep { name & !1 } else { name } * 32, 1024)
                    };
                    let at = base + py / 8 * stride + px / 8 * bytes;
                    let pos = py % 8 * 8 + px % 8;
                    if deep {
                        let value = usize::from(map.read(vram, at + pos));
                        if value != 0 {
                            color = if self.control & 1 << 31 != 0 {
                                extended.read16(vram, bank * 512 + value * 2) | OPAQUE
                            } else {
                                self.color(256 + value)
                            };
                        }
                    } else {
                        let pair = map.read(vram, at + pos / 2);
                        let value = usize::from(pair >> (pos % 2 * 4) & 15);
                        if value != 0 {
                            color = self.color(256 + bank * 16 + value);
                        }
                    }
                }
                if color & OPAQUE == 0 {
                    continue;
                }
                if style == 2 {
                    cell.window = true;
                    continue;
                }
                cell.color = color;
                cell.priority = priority;
                if let Some(places) = &mut places {
                    places[sx as usize] = from;
                }
                cell.alpha = match style {
                    1 => GLASS,
                    3 => bank as u8 + 1,
                    _ => 0,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accel::Fine, arm7::ArmBus, machine::Bus};

    fn blank() -> Picture {
        Picture {
            pixels: vec![0; 256 * 384],
            ..Picture::default()
        }
    }

    fn first_line(m: &mut Memory) -> Vec<u32> {
        let drawing = crate::drawing::Drawing::default();
        drawing.start(m, blank());
        drawing.line(m, 0);
        drawing.finish(m).pixels
    }

    #[test]
    fn a_capture_reaches_video_memory_and_later_lines() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write16(0x04000304, 0x8001);
        bus.write32(0x04000000, 0x00010000); // The backdrop alone.
        bus.write16(0x05000000, 31);
        bus.write8(0x04000241, 0x80);
        bus.write32(0x04000064, 0x8031_0010); // 256 by 192, into bank B.
        let drawing = crate::drawing::Drawing::default();
        drawing.start(&mut m, blank());
        for y in 0..192 {
            drawing.line(&mut m, y);
        }
        assert_eq!(m.io[0][0x67] & 128, 0);
        drawing.finish(&mut m);
        assert_eq!(m.vram[0x20000..0x20002], 0x801fu16.to_le_bytes());
        assert_eq!(m.vram[0x37ffe..0x38002], [0x1f, 0x80, 0, 0]);
        // The next picture shows it.
        Bus(&mut m, 0).write32(0x04000000, 0x0006_0000);
        assert_eq!(first_line(&mut m)[..2], [0; 2], "a new thread has no copy");
        m.redraw = u64::MAX >> 23 | crate::drawing::MAPS;
        assert_eq!(first_line(&mut m)[..2], [0xff0000; 2]);
    }

    #[test]
    fn layers_respect_priority_transparency_and_screen_assignment() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write16(0x04000304, 0x8001);
        bus.write32(0x04000000, 0x00011300);
        bus.write32(0x04001000, 0x00010100);
        bus.write8(0x04000240, 0x81);
        bus.write8(0x04000241, 0x82);
        bus.write8(0x04000248, 0x81);
        bus.write16(0x04000008, 0x0100);
        bus.write16(0x0400000a, 0x0201);
        bus.write16(0x04001008, 0x0100);
        bus.write16(0x05000002, 31);
        bus.write16(0x05000004, 31 << 5);
        bus.write16(0x05000202, 31 << 10);
        bus.write16(0x05000402, 31 << 10);
        bus.write16(0x06000020, 0x0010);
        bus.write16(0x06000040, 0x2222);
        bus.write16(0x06000800, 1);
        bus.write16(0x06001000, 2);
        bus.write16(0x06200000, 0x1111);
        bus.write16(0x06400020, 0x0011);
        bus.write16(0x07000002, 2);
        bus.write16(0x07000004, 1);
        let pixels = first_line(&mut m);
        assert_eq!(pixels[..4], [0x00ff00, 0xff0000, 0x0000ff, 0x0000ff]);
        assert_eq!(pixels[49152], 0x0000ff);
    }

    #[test]
    fn a_mosaic_makes_blocks_of_sprites() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write16(0x04000304, 0x8001);
        bus.write32(0x04000000, 0x0001_1010);
        bus.write8(0x04000240, 0x82);
        for i in 0..8 {
            bus.write16(0x05000200 + i * 2, i as u16);
        }
        // A tile whose lines count up from 0 to 7, the last ones lower.
        for y in 0..8 {
            bus.write32(0x06400000 + y * 4, 0x7654_3210 >> (y * 4));
        }
        bus.write16(0x07000002, 1); // At (1, 0).
        for other in 1..128 {
            bus.write16(0x07000000 + other * 8, 0x200);
        }
        let mut lines = |mosaic: bool| {
            let mut bus = Bus(&mut m, 0);
            bus.write16(0x07000000, if mosaic { 0x1000 } else { 0 });
            bus.write16(0x0400004c, 0x1200); // 3 across, 2 down.
            let drawing = crate::drawing::Drawing::default();
            m.redraw = u64::MAX >> 23 | crate::drawing::MAPS | crate::drawing::SMALL;
            drawing.start(&mut m, blank());
            (0..3).for_each(|y| drawing.line(&mut m, y));
            let pixels = drawing.finish(&mut m).pixels;
            [0, 1, 2].map(|y| {
                std::array::from_fn::<_, 9, _>(|x| {
                    ((pixels[y * WIDTH + x] >> 16) * 31).div_ceil(255)
                })
            })
        };
        let [first, second, _] = lines(false);
        assert_eq!(first, [0, 0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(second, [0, 1, 2, 3, 4, 5, 6, 7, 0]);
        let [first, second, third] = lines(true);
        assert_eq!(first, [0, 0, 0, 2, 2, 2, 5, 5, 5]);
        assert_eq!(second, first);
        assert_eq!(third, [0, 2, 2, 4, 4, 4, 7, 7, 7]);
    }

    #[test]
    fn windows_and_blending() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write16(0x04000304, 0x8001);
        bus.write32(0x04000000, 0x00012300); // BG0, BG1 and window 0.
        bus.write8(0x04000240, 0x81);
        bus.write16(0x04000008, 0x0100);
        bus.write16(0x0400000a, 0x0201);
        bus.write16(0x05000002, 31);
        bus.write16(0x05000004, 31 << 5);
        for x in 0..2 {
            bus.write32(0x06000020 + x * 32, 0x11111111 * (x + 1));
        }
        for x in 0..32 {
            bus.write16(0x06000800 + x * 2, 1);
            bus.write16(0x06001000 + x * 2, 2);
        }
        bus.write16(0x04000040, 4 << 8 | 8); // Pixels 4 to 7 of line 0.
        bus.write16(0x04000044, 1);
        bus.write16(0x04000048, 0x22); // BG1 inside, with effects.
        bus.write16(0x0400004a, 0x23);
        bus.write16(0x04000050, 0x0241); // BG0 over BG1.
        bus.write16(0x04000052, 0x0808);
        let pixels = first_line(&mut m);
        let half = 15 * 255 / 31;
        assert_eq!(pixels[3], half << 16 | half << 8);
        assert_eq!(pixels[4], 0xff00);
        assert_eq!(pixels[8], half << 16 | half << 8);
    }

    #[test]
    fn rotated_background_and_sprite() {
        let mut m = Memory::default();
        let mut bus = Bus(&mut m, 0);
        bus.write16(0x04000304, 0x8001);
        bus.write32(0x04000000, 0x00011415); // Mode 5, BG2 and sprites.
        bus.write8(0x04000240, 0x81);
        bus.write8(0x04000241, 0x82);
        bus.write16(0x0400000c, 0x4084); // A 256-pixel direct bitmap.
        // A quarter turn: along the screen is down the picture.
        bus.write32(0x04000020, 0x0100 << 16);
        bus.write32(0x04000024, 0);
        bus.write16(0x04000024, 0x0100);
        bus.write16(0x04000022, 0);
        bus.write16(0x06000000 + 3 * 512, 0x801f);
        // Sprite 0, turned the same way, over the backdrop at x = 16.
        bus.write16(0x07000000, 0x0100);
        bus.write16(0x07000002, 16);
        for (at, v) in [(6, 0), (14, 0x100), (22, 0x100), (30, 0)] {
            bus.write16(0x07000000 + at, v);
        }
        bus.write16(0x05000202, 31 << 10);
        bus.write16(0x06400000 + 5 * 4, 1);
        let pixels = first_line(&mut m);
        assert_eq!(pixels[2..5], [0, 0xff0000, 0]);
        assert_eq!(pixels[20..23], [0, 0x0000ff, 0]);
    }

    /// Whatever the registers and layers are, a finer 3D picture that has the
    /// same pixels gives the same line, and so does the short way.
    #[test]
    fn a_finer_line_shows_what_the_line_does() {
        let mut seed = 1u32;
        let mut roll = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 11) as u8
        };
        for round in 0..300 {
            let mut m = Scene::default();
            m.palette.fill_with(&mut roll);
            m.oam.fill_with(&mut roll);
            m.vram[..0x40000].fill_with(&mut roll);
            m.now.io[..0x70].fill_with(&mut roll);
            m.now.io[2] = m.now.io[2] & !3 | 1;
            m.now.io[0] = m.now.io[0] & !7 | 8;
            m.now.io[1] |= 1;
            m.now.io[0x305] = 128;
            // Banks for backgrounds, sprites and capture.
            m.now.io[0x240..0x243].copy_from_slice(&[0x81, 0x82, 0]);
            m.maps = crate::vram::Map::all(&m.now.io[..0x250]);
            if round % 2 == 0 {
                m.now.io[0x50..0x52].fill(0);
            }
            for p in &mut m.raster.pixels[..WIDTH] {
                p.color = std::array::from_fn(|_| roll() & 63);
                p.alpha = [0, 31, 31, roll() & 31][usize::from(roll() & 3)];
            }
            let mut fine = Fine::blank(2);
            for (i, p) in fine.pixels[..WIDTH * 4].iter_mut().enumerate() {
                *p = m.raster.pixels[i % (WIDTH * 2) / 2];
            }
            m.fine = Some(fine);
            let mut picture = blank();
            picture.enlarge(2);
            line(&mut m, &mut picture, 0);
            for (i, p) in picture.fine[..WIDTH * 4].iter().enumerate() {
                assert_eq!(*p, picture.pixels[i % (WIDTH * 2) / 2], "{round}, {i}");
            }
            let engine = Engine {
                m: m.seen(),
                now: &m.now,
                index: 0,
                regs: &m.now.io,
                control: u32::from_le_bytes(m.now.io[..4].try_into().unwrap()),
                y: 0,
            };
            let mixer = engine.mixer();
            let mut out = [0; WIDTH];
            engine.compose(&mixer, &mut out);
            let scroll = usize::from(word(&m.now.io, 0x10));
            for (x, c) in out.iter().enumerate() {
                let alpha = m.raster.pixels[(x + scroll) & 255].alpha;
                let whole = mixer.at(x, 0, (mixer.layers[0][x], alpha)).0;
                assert_eq!(*c, whole, "{round}, {x}");
            }
        }
    }

    #[test]
    fn a_captured_picture_stays_as_fine_as_it_was() {
        let mut m = Scene {
            fine: Some(Fine::blank(2)),
            ..Scene::default()
        };
        // Green, with a red dot in every pixel.
        for p in &mut m.raster.pixels {
            (p.color, p.alpha) = ([0, 62, 0], 31);
        }
        for (i, p) in m.fine.as_mut().unwrap().pixels.iter_mut().enumerate() {
            let red = i % 2 == 1 && i / 512 % 2 == 0;
            (p.color, p.alpha) = (if red { [62, 0, 0] } else { [0, 62, 0] }, 31);
        }
        let set = |m: &mut Scene, at: usize, v: u32| {
            m.now.io[at..at + 4].copy_from_slice(&v.to_le_bytes());
            m.maps = crate::vram::Map::all(&m.now.io[..0x250]);
        };
        // 3D alone, captured into bank C.
        set(&mut m, 0x304, 0x8000);
        set(&mut m, 0, 0x0001_0108);
        set(&mut m, 0x240, 0x0080_0000);
        set(&mut m, 0x64, 0x8132_0010);
        m.capturing = true;
        let mut picture = blank();
        picture.enlarge(2);
        line(&mut m, &mut picture, 0);
        let (red, green) = (0xff0000, 0x00ff00);
        let dots = |p: &Picture, y: usize| {
            let at = y * 1024;
            [
                p.fine[at],
                p.fine[at + 1],
                p.fine[at + 512],
                p.fine[at + 513],
            ]
        };
        assert_eq!(dots(&picture, 0), [green, red, green, green]);
        // Engine B shows it as a background.
        m.capturing = false;
        set(&mut m, 0x240, 0x0084_0000);
        set(&mut m, 0x1000, 0x0001_0405);
        set(&mut m, 0x100c, 0x4084);
        set(&mut m, 0x1020, 0x100);
        line(&mut m, &mut picture, 0);
        assert_eq!(dots(&picture, 192), [green, red, green, green]);
        // Engine A shows the bank itself.
        set(&mut m, 0x240, 0x0080_0000);
        set(&mut m, 0, 0x000a_0000);
        line(&mut m, &mut picture, 0);
        assert_eq!(dots(&picture, 0), [green, red, green, green]);
        // The program puts something else there.
        m.kept.as_mut().unwrap().forget(0x40000, 0x4000);
        line(&mut m, &mut picture, 0);
        assert_eq!(dots(&picture, 0), [green; 4]);
    }
}
