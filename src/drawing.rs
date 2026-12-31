//! Drawing on a thread of its own. It keeps a copy of the memory that
//! pictures are made from. The console sends what changed, then each line's
//! registers, in order, so the picture does not depend on the threads.
use crate::{
    accel::{Fine, Kept},
    frame::Picture,
    gx::Polygon,
    machine::Memory,
    ppu,
    raster::Raster,
    vram::{Map, PAGE},
};
use std::sync::{
    Arc,
    mpsc::{Receiver, Sender, channel},
};

/// Bits of [`Memory::redraw`] after the one for each page of video memory.
pub const SMALL: u64 = 1 << 62;
pub const MAPS: u64 = 1 << 63;

/// The registers that drawing reads: engine A with 3D, and engine B.
const ENGINE_A: usize = 0x400;
const ENGINE_B: std::ops::Range<usize> = 0x1000..0x1070;

/// What the pictures are made from.
pub struct Scene {
    pub io: Vec<u8>,
    pub palette: Vec<u8>,
    pub oam: Vec<u8>,
    pub vram: Vec<u8>,
    pub maps: [Map; 12],
    pub affine: [[[i32; 2]; 2]; 2],
    pub raster: Raster,
    /// The graphics chip, when it draws the 3D.
    pub fine: Option<Fine>,
    /// Its part of display captures, from the first one on.
    pub kept: Option<Kept>,
    pub capturing: bool,
    /// The line that came straight from main memory.
    pub sent: [u16; 256],
    /// Pixels of a display capture, with their places in video memory.
    pub captured: Vec<(u32, u16)>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            io: vec![0; ENGINE_B.end],
            palette: vec![0; 2048],
            oam: vec![0; 2048],
            vram: vec![0; 656 * 1024],
            maps: Map::all(&[0; 0x250]),
            affine: Default::default(),
            raster: Raster::default(),
            fine: None,
            kept: None,
            capturing: false,
            sent: [0; 256],
            captured: vec![],
        }
    }
}

struct Registers {
    a: [u8; ENGINE_A],
    b: [u8; ENGINE_B.end - ENGINE_B.start],
    affine: [[[i32; 2]; 2]; 2],
    capturing: bool,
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
    Registers(Box<Registers>),
    Polygons(Arc<Vec<Polygon>>, u32),
    Sent(Box<[u16; 256]>),
    Line(usize),
    /// Give the picture back.
    Finish,
}

impl Scene {
    /// Returns true when the picture is wanted back.
    fn take(&mut self, work: Work, picture: &mut Picture) -> bool {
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
            Work::Registers(r) => {
                self.io[..ENGINE_A].copy_from_slice(&r.a);
                self.io[ENGINE_B].copy_from_slice(&r.b);
                self.affine = r.affine;
                self.capturing = r.capturing;
            }
            Work::Polygons(polygons, mode) => self.render_3d(&polygons, mode),
            Work::Sent(line) => self.sent = *line,
            Work::Line(y) => ppu::line(self, picture, y),
            Work::Finish => return true,
        }
        false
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

    /// Bring the copy up to date.
    fn update(&self, m: &mut Memory) {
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
        self.send(Work::Registers(Box::new(Registers {
            a: m.io[0][..ENGINE_A].try_into().unwrap(),
            b: m.io[0][ENGINE_B].try_into().unwrap(),
            affine: m.affine,
            capturing: m.capturing,
        })));
    }

    pub fn start(&self, m: &mut Memory, picture: Picture) {
        ppu::start_frame(m);
        self.send(Work::Start(picture));
        if m.io[0][0x304] & 8 != 0 {
            self.update(m);
            self.send(Work::Polygons(m.gx.polygons.clone(), m.gx.shown_mode));
        }
    }

    pub fn line(&self, m: &mut Memory, y: usize) {
        self.update(m);
        if m.wants_line() {
            self.send(Work::Sent(Box::new(m.receive_line())));
        }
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
