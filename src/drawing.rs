//! Drawing on a thread of its own. It keeps a copy of the memory that
//! pictures are made from. The console sends what changed, then each line's
//! registers, in order, so the picture does not depend on the threads.
use crate::{
    accel::{Fine, Kept},
    frame::Picture,
    gx::Polygon,
    machine::Memory,
    ppu,
    raster::{Pixel, Raster},
    vram::{Map, PAGE},
};
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, Sender, channel},
};

/// Bits of [`Memory::redraw`] after the one for each page of video memory.
pub const SMALL: u64 = 1 << 62;
pub const MAPS: u64 = 1 << 63;

/// The end of the registers that drawing reads.
const REGISTERS: usize = 0x1070;
/// With a finer picture, this many lines wait to be drawn together.
const BATCH: usize = 48;
/// With fewer lines than this, threads cost more than they save.
const FEW: usize = 8;

/// What a line has of its own.
pub struct Now {
    pub io: [u8; REGISTERS],
    pub affine: [[[i32; 2]; 2]; 2],
    /// The line that came straight from main memory.
    pub sent: [u16; 256],
}

impl Default for Now {
    fn default() -> Self {
        Self {
            io: [0; REGISTERS],
            affine: Default::default(),
            sent: [0; 256],
        }
    }
}

/// What lines are drawn from, for any number of threads.
#[derive(Clone, Copy)]
pub struct Seen<'a> {
    pub palette: &'a [u8],
    pub oam: &'a [u8],
    pub vram: &'a [u8],
    pub maps: &'a [Map; 12],
    pub raster: &'a Raster,
    /// The graphics chip's 3D picture.
    pub fine: Option<&'a [Pixel]>,
    pub kept: Option<&'a Kept>,
}

/// What the pictures are made from.
pub struct Scene {
    pub now: Box<Now>,
    pub palette: Vec<u8>,
    pub oam: Vec<u8>,
    pub vram: Vec<u8>,
    pub maps: [Map; 12],
    pub raster: Raster,
    /// The graphics chip, when it draws the 3D.
    pub fine: Option<Fine>,
    /// It is at work on a picture, and whether the software drew that too.
    pub started: Option<bool>,
    /// Its part of display captures, from the first one on.
    pub kept: Option<Kept>,
    pub capturing: bool,
    /// Lines to be drawn, all from memory as it is.
    pub waiting: Vec<(usize, Box<Now>)>,
    /// Pixels of a display capture, with their places in video memory.
    pub captured: Vec<(u32, u16)>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            now: Box::default(),
            palette: vec![0; 2048],
            oam: vec![0; 2048],
            vram: vec![0; 656 * 1024],
            maps: Map::all(&[0; 0x250]),
            raster: Raster::default(),
            fine: None,
            started: None,
            kept: None,
            capturing: false,
            waiting: vec![],
            captured: vec![],
        }
    }
}

enum Work {
    /// Another state was loaded.
    Reset,
    /// Let the graphics chip draw 3D this many times finer, or not for 0.
    Accelerate(u32, Sender<Result<(), String>>),
    /// Draw the next lines into this.
    Start(Picture),
    Page(usize, Box<[u8]>),
    Small(Box<[u8]>),
    Maps(Box<[Map; 12]>),
    /// The registers, and whether a display capture is on.
    Registers(Box<Now>, bool),
    Polygons(Arc<Vec<Polygon>>, u32),
    Line(usize),
    /// Give the picture back.
    Finish,
}

impl Scene {
    /// Returns true when the picture is wanted back.
    fn take(&mut self, work: Work, picture: &mut Picture) -> bool {
        if !matches!(work, Work::Registers(..) | Work::Line(_)) {
            self.draw_waiting(picture);
        }
        match work {
            Work::Reset => {
                *self = Self {
                    fine: self.fine.take(),
                    ..Self::default()
                }
            }
            Work::Accelerate(scale, answer) => {
                // The old one goes first: two may not fit.
                self.fine = None;
                self.kept = None;
                let result = match scale {
                    0 => Ok(()),
                    _ => Fine::new(scale).map(|fine| self.fine = Some(fine)),
                };
                // Nobody may be waiting any more.
                let _ = answer.send(result);
            }
            Work::Start(buffer) => {
                *picture = buffer;
                picture.enlarge(self.fine.as_ref().map_or(1, |f| f.scale));
            }
            Work::Page(at, data) => {
                let page = &mut self.vram[at * PAGE..][..PAGE];
                // A capture comes back from the console as it was.
                if let Some(kept) = &mut self.kept
                    && *page != *data
                {
                    kept.forget(at * PAGE, PAGE);
                }
                page.copy_from_slice(&data);
            }
            Work::Small(data) => {
                self.palette.copy_from_slice(&data[..2048]);
                self.oam.copy_from_slice(&data[2048..]);
            }
            Work::Maps(maps) => self.maps = *maps,
            Work::Registers(now, capturing) => {
                self.now = now;
                self.capturing = capturing;
            }
            Work::Polygons(polygons, mode) => self.render_3d(&polygons, mode),
            Work::Line(y) if picture.scale > 1 && !self.capturing => {
                self.waiting.push((y, std::mem::take(&mut self.now)));
                if self.waiting.len() == BATCH {
                    self.draw_waiting(picture);
                }
            }
            Work::Line(y) => {
                self.draw_waiting(picture);
                self.settle_3d();
                ppu::line(self, picture, y);
            }
            Work::Finish => return true,
        }
        false
    }
}

impl Scene {
    pub fn seen(&self) -> Seen<'_> {
        Seen {
            palette: &self.palette,
            oam: &self.oam,
            vram: &self.vram,
            maps: &self.maps,
            raster: &self.raster,
            fine: self.fine.as_ref().map(|fine| &fine.pixels[..]),
            kept: self.kept.as_ref(),
        }
    }

    /// Lines share nothing that changes, so the picture is the same on any
    /// number of threads.
    fn draw_waiting(&mut self, picture: &mut Picture) {
        let waiting = std::mem::take(&mut self.waiting);
        if waiting.is_empty() {
            return;
        }
        self.settle_3d();
        let seen = self.seen();
        let threads = if waiting.len() < FEW {
            1
        } else {
            self.raster.threads
        };
        let lines = Mutex::new(ppu::rows(picture, &waiting));
        let work = || {
            loop {
                let next = lines.lock().unwrap().next();
                let Some((y, now, rows)) = next else { break };
                for (index, row) in rows.into_iter().enumerate() {
                    ppu::show(seen, now, index, y, row, false);
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(work);
            }
            work();
        });
    }
}

type Drawn = (Picture, Vec<(u32, u16)>);

/// The console's end of the drawing thread.
pub struct Drawing {
    work: Sender<Work>,
    done: Receiver<Drawn>,
}

impl Default for Drawing {
    fn default() -> Self {
        let (work, orders) = channel();
        let (finished, done) = channel();
        std::thread::Builder::new()
            .name("drawing".into())
            .spawn(move || {
                let mut scene = Scene::default();
                let mut picture = Picture::default();
                // Ends when the console is gone.
                for order in orders {
                    if scene.take(order, &mut picture) {
                        let captured = std::mem::take(&mut scene.captured);
                        if finished
                            .send((std::mem::take(&mut picture), captured))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            })
            .expect("no thread to draw on");
        Self { work, done }
    }
}

impl Drawing {
    fn send(&self, work: Work) {
        self.work.send(work).expect("the drawing thread stopped");
    }

    /// Forget everything. The next frame sends all of memory again.
    pub fn reset(&self) {
        self.send(Work::Reset);
    }

    /// Draw 3D on the graphics chip, `scale` times finer, or not for 0. After
    /// an error it is off.
    pub fn accelerate(&self, scale: u32) -> Result<(), String> {
        let (answer, result) = channel();
        self.send(Work::Accelerate(scale, answer));
        result.recv().expect("the drawing thread stopped")
    }

    /// Bring the copy up to date, for a line or for 3D.
    fn update(&self, m: &mut Memory, line: bool) {
        let mut changed = std::mem::take(&mut m.redraw);
        if changed & SMALL != 0 {
            self.send(Work::Small([&m.palette[..], &m.oam].concat().into()));
        }
        if changed & MAPS != 0 {
            self.send(Work::Maps(Box::new(m.maps)));
        }
        changed &= !(SMALL | MAPS);
        while changed != 0 {
            let page = changed.trailing_zeros() as usize;
            changed &= changed - 1;
            self.send(Work::Page(page, m.vram[page * PAGE..][..PAGE].into()));
        }
        let mut now = Box::new(Now {
            affine: m.affine,
            ..Now::default()
        });
        now.io.copy_from_slice(&m.io[0][..REGISTERS]);
        if line && m.wants_line() {
            now.sent = m.receive_line();
        }
        self.send(Work::Registers(now, m.capturing));
    }

    pub fn start(&self, m: &mut Memory, picture: Picture) {
        ppu::start_frame(m);
        self.send(Work::Start(picture));
        if m.io[0][0x304] & 8 != 0 {
            self.update(m, false);
            self.send(Work::Polygons(m.gx.polygons.clone(), m.gx.shown_mode));
        }
    }

    pub fn line(&self, m: &mut Memory, y: usize) {
        self.update(m, true);
        self.send(Work::Line(y));
        ppu::end_line(m, y);
    }

    /// Wait for the lines so far. A display capture reaches video memory here.
    pub fn finish(&self, m: &mut Memory) -> Picture {
        self.send(Work::Finish);
        let (picture, captured) = self.done.recv().expect("the drawing thread stopped");
        for (at, color) in captured {
            let at = at as usize;
            m.vram[at..at + 2].copy_from_slice(&color.to_le_bytes());
            m.redraw |= 1 << (at / PAGE);
        }
        picture
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines that wait for others, and lines of a display capture.
    #[test]
    fn lines_wait_for_the_graphics_chip() {
        for capturing in [false, true] {
            let mut scene = Scene {
                fine: Some(Fine::blank(2)),
                ..Scene::default()
            };
            let mut picture = Picture::default();
            let buffer = Picture {
                pixels: vec![0; 256 * 384],
                ..Picture::default()
            };
            scene.take(Work::Start(buffer), &mut picture);
            let mut now = Box::new(Now::default());
            // Only 3D, and nothing on the second engine: that would be white
            // if it were off.
            now.io[0x1002] = 1;
            now.io[..4].copy_from_slice(&(1u32 << 16 | 1 << 8 | 1 << 3).to_le_bytes());
            now.io[0x304..0x306].copy_from_slice(&0x820fu16.to_le_bytes());
            let again = Now {
                io: now.io,
                ..Now::default()
            };
            scene.take(Work::Registers(now, capturing), &mut picture);
            scene.take(Work::Polygons(Arc::default(), 0), &mut picture);
            scene.take(Work::Registers(Box::new(again), capturing), &mut picture);
            scene.take(Work::Line(0), &mut picture);
            scene.take(Work::Finish, &mut picture);
            let white = |p: &u32| p & 0xff_ffff == 0xff_ffff;
            assert!(picture.fine.iter().any(white), "capturing: {capturing}");
            let reduced = scene.raster.pixels[0].alpha == 31;
            assert_eq!(reduced, !capturing, "the software's own");
        }
    }

    /// Registers, palettes and tiles change on the way down the screen.
    #[test]
    fn lines_drawn_together_are_the_same_as_one_by_one() {
        let mut seed = 1u32;
        let mut roll = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as u8
        };
        let mut io = [0; REGISTERS];
        for engine in [0, 0x1000] {
            io[engine..engine + 0x70].fill_with(&mut roll);
            // Text, 3D on engine A, all layers, and no windows.
            io[engine] = 8;
            io[engine + 1] = 31;
            io[engine + 2] = 1;
        }
        io[0x240..0x244].copy_from_slice(&[0x81, 0x82, 0x84, 0x84]);
        let mut pages: Vec<Vec<u8>> = vec![];
        for _ in 0..40 {
            pages.push((0..PAGE).map(|_| roll()).collect());
        }
        let small: Vec<Vec<u8>> = (0..3)
            .map(|_| (0..4096).map(|_| roll()).collect())
            .collect();
        let dots: Vec<u8> = (0..256 * 192 * 4 * 4).map(|_| roll() & 63).collect();
        let draw = |together: bool| {
            let mut scene = Scene {
                fine: Some(Fine::blank(2)),
                ..Scene::default()
            };
            scene.raster.threads = 4;
            for (p, d) in scene
                .fine
                .as_mut()
                .unwrap()
                .pixels
                .iter_mut()
                .zip(dots.as_chunks().0)
            {
                let [r, g, b, alpha] = *d;
                *p = Pixel {
                    color: [r, g, b],
                    alpha: alpha.min(31),
                };
            }
            let mut picture = Picture::default();
            let buffer = Picture {
                pixels: vec![0; 256 * 384],
                ..Picture::default()
            };
            scene.take(Work::Start(buffer), &mut picture);
            scene.take(Work::Maps(Box::new(Map::all(&io[..0x250]))), &mut picture);
            for y in 0..192 {
                if y % 50 == 0 {
                    scene.take(Work::Small(small[y / 50 % 3][..].into()), &mut picture);
                }
                if y % 30 == 0 {
                    let page = pages[y / 30][..].into();
                    scene.take(Work::Page(y / 30 % 2, page), &mut picture);
                }
                if y > 100 && y % 5 == 0 {
                    continue; // So that some lines are missing.
                }
                let mut now = Box::new(Now::default());
                now.io = io;
                now.io[0x14] = y as u8;
                now.io[0x305] = (y / 70 * 128) as u8;
                scene.take(Work::Registers(now, false), &mut picture);
                if together {
                    scene.take(Work::Line(y), &mut picture);
                } else {
                    ppu::line(&mut scene, &mut picture, y);
                }
            }
            assert!(scene.take(Work::Finish, &mut picture));
            assert!(scene.waiting.is_empty());
            picture
        };
        let (a, b) = (draw(true), draw(false));
        assert!(a.pixels == b.pixels && a.fine == b.fine);
        assert!(a.fine.iter().any(|&p| p != a.fine[0]));
    }
}
