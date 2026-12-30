//! The geometry engine: matrices, lighting, clipping and polygon lists.
//!
//! Commands take effect as they arrive, but the time each takes is kept, so
//! that the FIFO fills, empties and holds up the CPU as it should. A buffer
//! swap holds back everything after it until the next vertical blank.
use crate::state::{Reader, Writer};
use std::collections::VecDeque;

type Matrix = [i32; 16];
const ONE: i32 = 1 << 12;
const IDENTITY: Matrix = [ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE];
const MAX_POLYGONS: usize = 2048;
const MAX_VERTICES: usize = 6144;

/// A corner on the screen, ready to draw.
#[derive(Clone, Copy, Default)]
pub struct Corner {
    pub x: i32,
    pub y: i32,
    /// The same place in sixteenths of a pixel, for [`crate::accel`].
    pub fine: [i32; 2],
    pub z: i32,
    pub w: i32,
    /// Red, green and blue, 0-63.
    pub color: [i32; 3],
    /// Texture position with 4 fraction bits.
    pub texture: [i32; 2],
}

#[derive(Clone, Default)]
pub struct Polygon {
    pub attr: u32,
    pub texture: u32,
    pub palette: u32,
    pub corners: Vec<Corner>,
}

impl Polygon {
    pub fn alpha(&self) -> u32 {
        self.attr >> 16 & 31
    }
    /// Drawn after the opaque polygons.
    pub fn translucent(&self) -> bool {
        matches!(self.alpha(), 1..=30) || matches!(self.texture >> 26 & 7, 1 | 6)
    }
}

/// A vertex before the perspective division.
#[derive(Clone, Copy, Default)]
struct Vertex {
    at: [i32; 4],
    color: [i32; 3],
    texture: [i32; 2],
}

#[derive(Clone)]
pub struct Gx {
    /// The half-received command word, its parameters and what follows a swap.
    packed: u32,
    packed_seen: usize,
    params: Vec<u32>,
    waiting: VecDeque<(u8, u32)>,
    swapping: bool,
    swap_mode: u32,
    irq_mode: u8,
    stack_error: bool,
    /// The current bus tick, when the last command so far ends, and when the
    /// swap can happen.
    now: u64,
    done: u64,
    ready: u64,
    /// When the commands not finished yet end, with their FIFO entries, and
    /// how many entries that is.
    queue: VecDeque<(u64, u8)>,
    queued: u32,

    mode: u32,
    projection: Matrix,
    position: Matrix,
    direction: Matrix,
    texture: Matrix,
    clip: Matrix,
    projection_stack: Matrix,
    texture_stack: Matrix,
    position_stack: [Matrix; 32],
    direction_stack: [Matrix; 32],
    projection_level: u8,
    level: u8,

    color: [i32; 3],
    raw_texture: [i32; 2],
    cur_texture: [i32; 2],
    texture_params: u32,
    palette_base: u32,
    next_attr: u32,
    attr: u32,
    materials: [u32; 2],
    lights: [[i32; 3]; 4],
    light_colors: [u32; 4],
    shininess: [u8; 128],
    vertex: [i32; 3],
    viewport: u32,

    primitive: u32,
    strip: Vec<Vertex>,
    odd: bool,

    building: Vec<Polygon>,
    vertices: usize,
    /// What the rasterizer draws, and its sorting and depth mode.
    pub polygons: std::sync::Arc<Vec<Polygon>>,
    pub shown_mode: u32,

    position_result: [i32; 4],
    direction_result: [i32; 3],
    box_visible: bool,
}

impl Default for Gx {
    fn default() -> Self {
        Self {
            packed: 0,
            packed_seen: 0,
            params: vec![],
            waiting: VecDeque::new(),
            swapping: false,
            swap_mode: 0,
            irq_mode: 0,
            stack_error: false,
            now: 0,
            done: 0,
            ready: 0,
            queue: VecDeque::new(),
            queued: 0,
            mode: 0,
            projection: IDENTITY,
            position: IDENTITY,
            direction: IDENTITY,
            texture: IDENTITY,
            clip: IDENTITY,
            projection_stack: IDENTITY,
            texture_stack: IDENTITY,
            position_stack: [IDENTITY; 32],
            direction_stack: [IDENTITY; 32],
            projection_level: 0,
            level: 0,
            color: [63; 3],
            raw_texture: [0; 2],
            cur_texture: [0; 2],
            texture_params: 0,
            palette_base: 0,
            next_attr: 0,
            attr: 0,
            materials: [0; 2],
            lights: [[0; 3]; 4],
            light_colors: [0; 4],
            shininess: [0; 128],
            vertex: [0; 3],
            viewport: 0xbfff_0000,
            primitive: 0,
            strip: vec![],
            odd: false,
            building: vec![],
            vertices: 0,
            polygons: Default::default(),
            shown_mode: 0,
            position_result: [0; 4],
            direction_result: [0; 3],
            box_visible: false,
        }
    }
}

/// `a` first, then `b`, for row vectors.
fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| {
        let row = &a[i / 4 * 4..][..4];
        let sum: i64 = (0..4)
            .map(|k| i64::from(row[k]) * i64::from(b[k * 4 + i % 4]))
            .fold(0, i64::wrapping_add);
        (sum >> 12) as i32
    })
}

fn transform(v: [i32; 4], m: &Matrix) -> [i32; 4] {
    std::array::from_fn(|i| {
        let sum: i64 = (0..4)
            .map(|k| i64::from(v[k]) * i64::from(m[k * 4 + i]))
            .fold(0, i64::wrapping_add);
        (sum >> 12) as i32
    })
}

/// The three 10-bit signed fields of a packed vector.
fn tens(v: u32) -> [i32; 3] {
    [22, 12, 2].map(|up| (v << up) as i32 >> 22)
}

fn color5(v: u32) -> [i32; 3] {
    [0, 5, 10].map(|shift| (v >> shift & 31) as i32)
}

pub fn widen(c: i32) -> i32 {
    c * 2 + i32::from(c != 0)
}

fn halves(v: u32) -> [i32; 2] {
    [i32::from(v as i16), v as i32 >> 16]
}

/// Work out something for every command ahead of time.
macro_rules! by_command {
    ($count:ident) => {{
        let mut all = [0u8; 256];
        let mut i = 0;
        while i < 256 {
            all[i] = $count(i as u8);
            i += 1;
        }
        all
    }};
}

static PARAMETERS: [u8; 256] = by_command!(count_parameters);
static CLOCKS: [u8; 256] = by_command!(count_clocks);

fn parameters(command: u8) -> usize {
    PARAMETERS[usize::from(command)].into()
}

/// Bus clocks a command takes.
fn duration(command: u8) -> u64 {
    CLOCKS[usize::from(command)].into()
}

const fn count_parameters(command: u8) -> u8 {
    match command {
        0x16 | 0x18 => 16,
        0x17 | 0x19 => 12,
        0x1a => 9,
        0x1b | 0x1c | 0x70 => 3,
        0x23 | 0x71 => 2,
        0x34 => 32,
        0x10 | 0x12..=0x14 | 0x20..=0x22 | 0x24..=0x2b | 0x30..=0x33 => 1,
        0x40 | 0x50 | 0x60 | 0x72 => 1,
        _ => 0,
    }
}

const fn count_clocks(command: u8) -> u8 {
    match command {
        0x11 | 0x13 => 17,
        0x12 | 0x14 => 36,
        0x15 => 19,
        0x16 => 34,
        0x17 | 0x19 => 30,
        0x18 => 35,
        0x1a => 28,
        0x1b | 0x1c => 22,
        0x21 | 0x23 | 0x71 => 9,
        0x24..=0x28 => 8,
        0x30 | 0x31 => 4,
        0x32 => 6,
        0x34 => 32,
        0x70 => 103,
        0x72 => 5,
        _ => 1,
    }
}
/// Bus clocks a buffer swap takes.
const SWAP: u64 = 392;
const FIFO: u32 = 256;

impl Gx {
    /// Go on to a bus tick.
    #[inline]
    pub fn set_time(&mut self, now: u64) {
        self.now = self.now.max(now);
        while let Some(&(end, entries)) = self.queue.front()
            && end <= self.now
        {
            self.queue.pop_front();
            self.queued -= u32::from(entries);
        }
    }

    /// If more is queued than the FIFO holds, the clocks until it fits.
    #[inline]
    pub fn make_room(&mut self) -> u64 {
        let start = self.now;
        while self.queued > FIFO {
            let end = self.queue.front().map_or(self.now, |entry| entry.0);
            self.set_time(end);
        }
        self.now - start
    }

    /// Take the time for a command.
    fn spend(&mut self, command: u8) {
        // The direction matrix is multiplied as well.
        let both = self.mode == 2 && matches!(command, 0x18..=0x1a | 0x1c);
        let time = duration(command) + if both { 30 } else { 0 };
        self.done = self.done.max(self.now) + time;
        if command == 0x50 {
            self.ready = self.done;
        }
        let entries = parameters(command).max(1) as u8;
        self.queue.push_back((self.done, entries));
        self.queued += u32::from(entries);
    }

    fn level(&self) -> usize {
        self.queued as usize + self.waiting.len()
    }

    pub fn save_times(&self, w: &mut Writer) {
        w.u64(self.now);
        w.u64(self.done);
        w.u64(self.ready);
        w.u32(self.queue.len() as u32);
        for &(end, entries) in &self.queue {
            w.u64(end);
            w.u8(entries);
        }
    }

    pub fn load_times(&mut self, r: &mut Reader) -> Result<(), String> {
        self.now = r.u64()?;
        self.done = r.u64()?;
        self.ready = r.u64()?;
        self.queue.clear();
        self.queued = 0;
        for _ in 0..r.u32()? {
            let (end, entries) = (r.u64()?, r.u8()?);
            self.queue.push_back((end, entries));
            self.queued += u32::from(entries);
        }
        Ok(())
    }

    /// A word written to the FIFO (below 0x40) or a command's own port.
    pub fn write(&mut self, at: u32, v: u32) {
        if at >= 0x40 {
            self.feed((at >> 2) as u8, v);
            return;
        }
        if self.packed == 0 {
            self.packed = v;
            self.skip_bare();
            return;
        }
        let command = self.packed as u8;
        self.feed(command, v);
        // Counted here too, since a waiting swap leaves `params` alone.
        self.packed_seen += 1;
        if self.packed_seen >= parameters(command) {
            self.packed_seen = 0;
            self.packed >>= 8;
            self.skip_bare();
        }
    }

    /// Run the packed commands that take no parameters.
    fn skip_bare(&mut self) {
        while self.packed != 0 && parameters(self.packed as u8) == 0 {
            let command = self.packed as u8;
            if command != 0 {
                self.feed(command, 0);
            }
            self.packed >>= 8;
        }
    }

    fn feed(&mut self, command: u8, v: u32) {
        if self.swapping {
            self.waiting.push_back((command, v));
            return;
        }
        let need = parameters(command);
        if need > 1 {
            self.params.push(v);
            if self.params.len() < need {
                return;
            }
            let params = std::mem::take(&mut self.params);
            self.run(command, &params);
            self.params = params;
            self.params.clear();
        } else {
            self.run(command, &[v]);
        }
    }

    /// Vertical blank: show the finished list, then catch up.
    /// If the list is not finished in time, it is shown a frame later.
    pub fn swap(&mut self, tick: u64) {
        self.set_time(tick);
        if !self.swapping || self.ready > tick {
            return;
        }
        self.done = self.done.max(tick) + SWAP;
        self.swapping = false;
        self.shown_mode = self.swap_mode;
        self.polygons = std::mem::take(&mut self.building).into();
        self.vertices = 0;
        while !self.swapping
            && let Some((command, v)) = self.waiting.pop_front()
        {
            self.feed(command, v);
        }
    }

    pub fn working(&self) -> bool {
        self.done > self.now
    }

    /// Whether the FIFO's level can raise an interrupt.
    #[inline]
    pub fn irq_on(&self) -> bool {
        matches!(self.irq_mode, 1 | 2)
    }

    pub fn wants_data(&self) -> bool {
        match self.irq_mode {
            1 => self.level() < 128,
            2 => self.level() == 0,
            _ => false,
        }
    }

    pub fn write_status(&mut self, byte: u32, v: u8) {
        if byte == 1 && v & 128 != 0 {
            self.stack_error = false;
            self.projection_level = 0;
        }
        if byte == 3 {
            self.irq_mode = v >> 6;
        }
    }

    pub fn read(&self, at: u32) -> u32 {
        let at = at as usize & 0xfff;
        match at {
            0x600 => {
                let queued = self.level().min(256) as u32;
                u32::from(self.box_visible) << 1
                    | u32::from(self.level & 31) << 8
                    | u32::from(self.projection_level) << 13
                    | u32::from(self.stack_error) << 15
                    | queued << 16
                    | u32::from(queued < 128) << 25
                    | u32::from(queued == 0) << 26
                    | u32::from(self.swapping || self.done > self.now) << 27
                    | u32::from(self.irq_mode) << 30
            }
            0x604 => self.building.len() as u32 | (self.vertices as u32) << 16,
            0x620..0x630 => self.position_result[(at - 0x620) / 4] as u32,
            0x630 => {
                (self.direction_result[0] as u32 & 0xffff) | (self.direction_result[1] as u32) << 16
            }
            0x634 => self.direction_result[2] as u32 & 0xffff,
            0x640..0x680 => self.clip[(at - 0x640) / 4] as u32,
            0x680..0x6a4 => {
                let i = (at - 0x680) / 4;
                self.direction[i / 3 * 4 + i % 3] as u32
            }
            _ => 0,
        }
    }

    fn run(&mut self, command: u8, p: &[u32]) {
        let v = p[0];
        self.spend(command);
        match command {
            0x10 => self.mode = v & 3,
            0x11 => self.push(),
            0x12 => self.pop((v << 26) as i32 >> 26),
            0x13 => match self.mode {
                0 => self.projection_stack = self.projection,
                3 => self.texture_stack = self.texture,
                _ => {
                    let i = v as usize & 31;
                    self.stack_error |= i == 31;
                    self.position_stack[i] = self.position;
                    self.direction_stack[i] = self.direction;
                }
            },
            0x14 => {
                match self.mode {
                    0 => self.projection = self.projection_stack,
                    3 => self.texture = self.texture_stack,
                    _ => {
                        let i = v as usize & 31;
                        self.stack_error |= i == 31;
                        self.position = self.position_stack[i];
                        self.direction = self.direction_stack[i];
                    }
                }
                self.reclip();
            }
            0x15 => self.set_matrix(IDENTITY),
            0x16 => self.set_matrix(std::array::from_fn(|i| p[i] as i32)),
            0x17 => self.set_matrix(rows(p, 4)),
            0x18 => self.combine(std::array::from_fn(|i| p[i] as i32), true),
            0x19 => self.combine(rows(p, 4), true),
            0x1a => self.combine(rows(p, 3), true),
            0x1b => {
                let mut m = IDENTITY;
                for i in 0..3 {
                    m[i * 5] = p[i] as i32;
                }
                // Normals keep their length.
                self.combine(m, false);
            }
            0x1c => {
                let mut m = IDENTITY;
                for i in 0..3 {
                    m[12 + i] = p[i] as i32;
                }
                self.combine(m, true);
            }
            0x20 => self.color = color5(v).map(widen),
            0x21 => self.normal(v),
            0x22 => {
                self.raw_texture = halves(v);
                self.cur_texture = self.raw_texture;
                if self.texture_params >> 30 == 1 {
                    let [s, t] = self.raw_texture.map(i64::from);
                    let m = self.texture.map(i64::from);
                    self.cur_texture = [0, 1]
                        .map(|i| ((s * m[i] + t * m[4 + i] + m[8 + i] + m[12 + i]) >> 12) as i32);
                }
            }
            0x23 => {
                let [x, y] = halves(v);
                self.emit([x, y, halves(p[1])[0]]);
            }
            0x24 => self.emit(tens(v).map(|c| c << 6)),
            0x25 => self.emit([halves(v)[0], halves(v)[1], self.vertex[2]]),
            0x26 => self.emit([halves(v)[0], self.vertex[1], halves(v)[1]]),
            0x27 => self.emit([self.vertex[0], halves(v)[0], halves(v)[1]]),
            0x28 => {
                let d = tens(v);
                self.emit(std::array::from_fn(|i| {
                    i32::from((self.vertex[i] + d[i]) as i16)
                }));
            }
            0x29 => self.next_attr = v,
            0x2a => self.texture_params = v,
            0x2b => self.palette_base = v & 0x1fff,
            0x30 | 0x31 => {
                self.materials[usize::from(command & 1)] = v;
                if command == 0x30 && v & 0x8000 != 0 {
                    self.color = color5(v).map(widen);
                }
            }
            0x32 => {
                let l = tens(v);
                self.lights[v as usize >> 30] = self.turn(l);
            }
            0x33 => self.light_colors[v as usize >> 30] = v,
            0x34 => {
                for (i, word) in p.iter().enumerate() {
                    self.shininess[i * 4..][..4].copy_from_slice(&word.to_le_bytes());
                }
            }
            0x40 => {
                self.primitive = v & 3;
                self.attr = self.next_attr;
                self.strip.clear();
                self.odd = false;
            }
            0x50 => {
                self.swapping = true;
                self.swap_mode = v & 3;
            }
            0x60 => self.viewport = v,
            0x70 => self.box_test(p),
            0x71 => {
                let [x, y] = halves(v);
                self.vertex = [x, y, halves(p[1])[0]];
                self.position_result = transform([x, y, self.vertex[2], ONE], &self.clip);
            }
            0x72 => {
                let n = self.turn(tens(v).map(|c| c << 3));
                self.direction_result = n.map(|c| c << 19 >> 19);
            }
            _ => (),
        }
    }

    /// A vector turned by the direction matrix.
    fn turn(&self, v: [i32; 3]) -> [i32; 3] {
        let [x, y, z, _] = transform([v[0], v[1], v[2], 0], &self.direction);
        [x, y, z]
    }

    fn push(&mut self) {
        match self.mode {
            0 => {
                self.projection_stack = self.projection;
                self.stack_error |= self.projection_level != 0;
                self.projection_level ^= 1;
            }
            3 => self.texture_stack = self.texture,
            _ => {
                let i = usize::from(self.level & 31);
                self.position_stack[i] = self.position;
                self.direction_stack[i] = self.direction;
                self.stack_error |= self.level >= 31;
                self.level = (self.level + 1) & 63;
            }
        }
    }

    fn pop(&mut self, count: i32) {
        match self.mode {
            0 => {
                self.stack_error |= self.projection_level == 0;
                self.projection_level ^= 1;
                self.projection = self.projection_stack;
                self.reclip();
            }
            3 => self.texture = self.texture_stack,
            _ => {
                self.level = (i32::from(self.level) - count) as u8 & 63;
                self.stack_error |= self.level >= 31;
                let i = usize::from(self.level & 31);
                self.position = self.position_stack[i];
                self.direction = self.direction_stack[i];
                self.reclip();
            }
        }
    }

    fn reclip(&mut self) {
        self.clip = multiply(&self.position, &self.projection);
    }

    fn set_matrix(&mut self, m: Matrix) {
        match self.mode {
            0 => self.projection = m,
            1 => self.position = m,
            2 => {
                self.position = m;
                self.direction = m;
            }
            _ => self.texture = m,
        }
        self.reclip();
    }

    fn combine(&mut self, m: Matrix, directions: bool) {
        match self.mode {
            0 => self.projection = multiply(&m, &self.projection),
            1 | 2 => {
                self.position = multiply(&m, &self.position);
                if self.mode == 2 && directions {
                    self.direction = multiply(&m, &self.direction);
                }
            }
            _ => self.texture = multiply(&m, &self.texture),
        }
        self.reclip();
    }

    fn normal(&mut self, v: u32) {
        let raw = tens(v);
        if self.texture_params >> 30 == 2 {
            self.texture_from(raw, 21);
        }
        let n = self.turn(raw);
        let [diffuse, ambient] = [0, 16].map(|s| color5(self.materials[0] >> s));
        let [specular, emission] = [0, 16].map(|s| color5(self.materials[1] >> s));
        let mut color = emission;
        for light in 0..4 {
            if self.attr >> light & 1 == 0 {
                continue;
            }
            let l = self.lights[light];
            let shade = (-(l[0] * n[0] + l[1] * n[1] + l[2] * n[2]) >> 10).clamp(0, 255);
            // The half-way vector to a viewer looking along -z.
            let half = [l[0] >> 1, l[1] >> 1, (l[2] - 512) >> 1];
            let dot = -(half[0] * n[0] + half[1] * n[1] + half[2] * n[2]) >> 10;
            let mut shine = match dot {
                ..0 => 0,
                0..=255 => (((dot * dot) >> 7) - 256).max(0),
                _ => 255,
            }
            .min(255);
            if self.materials[1] & 0x8000 != 0 {
                shine = i32::from(self.shininess[shine as usize >> 1]);
            }
            let lit = color5(self.light_colors[light]);
            for i in 0..3 {
                color[i] += (diffuse[i] * lit[i] * shade) >> 13;
                color[i] += (specular[i] * lit[i] * shine) >> 13;
                color[i] += (ambient[i] * lit[i]) >> 5;
            }
        }
        self.color = color.map(|c| widen(c.min(31)));
    }

    /// Texture coordinates generated from a normal or a position.
    fn texture_from(&mut self, v: [i32; 3], shift: u32) {
        let m = &self.texture;
        self.cur_texture = std::array::from_fn(|i| {
            let sum: i64 = (0..3)
                .map(|k| i64::from(v[k]) * i64::from(m[k * 4 + i]))
                .sum();
            self.raw_texture[i].wrapping_add((sum >> shift) as i32)
        });
    }

    fn emit(&mut self, v: [i32; 3]) {
        self.vertex = v;
        if self.texture_params >> 30 == 3 {
            self.texture_from(v, 24);
        }
        self.strip.push(Vertex {
            at: transform([v[0], v[1], v[2], ONE], &self.clip),
            color: self.color,
            texture: self.cur_texture,
        });
        let kept = match (self.primitive, &self.strip[..]) {
            (0, &[a, b, c]) => {
                self.add(&[a, b, c]);
                0
            }
            (1, &[a, b, c, d]) => {
                self.add(&[a, b, c, d]);
                0
            }
            // Every other triangle of a strip runs the other way round.
            (2, &[a, b, c]) => {
                self.add(&if self.odd { [b, a, c] } else { [a, b, c] });
                2
            }
            (3, &[a, b, c, d]) => {
                self.add(&[a, b, d, c]);
                2
            }
            _ => return,
        };
        self.odd = !self.odd;
        self.strip.drain(..self.strip.len() - kept);
    }

    fn add(&mut self, corners: &[Vertex]) {
        if self.building.len() >= MAX_POLYGONS || !self.faces_us(corners) {
            return;
        }
        // Polygons crossing the far plane are dropped unless the game asks.
        let beyond = |v: &Vertex| v.at[2] > v.at[3];
        if self.attr & 1 << 12 == 0 && corners.iter().any(beyond) {
            return;
        }
        let in_view = |v: &Vertex| {
            let w = i64::from(v.at[3]);
            v.at[..3].iter().all(|&c| i64::from(c).abs() <= w)
        };
        let mut clipped = vec![];
        let mut corners = corners;
        if !corners.iter().all(in_view) {
            clipped.extend_from_slice(corners);
            for axis in [2, 0, 1] {
                for sign in [1, -1] {
                    clipped = clip(&clipped, axis, sign);
                }
            }
            corners = &clipped;
        }
        if corners.len() < 3 || self.vertices + corners.len() > MAX_VERTICES {
            return;
        }
        self.vertices += corners.len();
        let polygon = Polygon {
            attr: self.attr,
            texture: self.texture_params,
            palette: self.palette_base,
            corners: corners.iter().map(|v| self.project(v)).collect(),
        };
        self.building.push(polygon);
    }

    fn faces_us(&self, c: &[Vertex]) -> bool {
        let [a, b, c] = [0, 1, 2].map(|i| [c[i].at[0], c[i].at[1], c[i].at[3]]);
        // The sum of six products of three numbers. Those of 20 bits, and
        // differences of 21, fit in 64 bits.
        let small = |v: &[i32; 3]| v.iter().all(|c| (-1 << 19..1 << 19).contains(c));
        let side = if [a, b, c].iter().all(small) {
            let [a, b, c] = [a, b, c].map(|v| v.map(i64::from));
            volume(a, b, c).signum()
        } else {
            let [a, b, c] = [a, b, c].map(|v| v.map(i128::from));
            volume(a, b, c).signum() as i64
        };
        (side <= 0 && self.attr & 128 != 0) || (side >= 0 && self.attr & 64 != 0)
    }

    fn project(&self, v: &Vertex) -> Corner {
        let [left, bottom, right, top] = self.viewport.to_le_bytes().map(i64::from);
        let [x, y, z, w] = v.at.map(i64::from);
        let w = w.max(1);
        let width = (right - left + 1).max(0);
        let height = (top - bottom + 1).max(0);
        let fine = |v: i64, size: i64, from: i64, most: i64| {
            (v * size * 8 / w + from * 16).clamp(0, most * 16) as i32
        };
        Corner {
            fine: [
                fine(x + w, width, left, 256),
                fine(w - y, height, 191 - top, 192),
            ],
            x: ((x + w) * width / (2 * w) + left).clamp(0, 256) as i32,
            y: ((w - y) * height / (2 * w) + 191 - top).clamp(0, 192) as i32,
            z: ((z * 0x4000 / w + 0x3fff) * 0x200).clamp(0, 0xff_ffff) as i32,
            w: w.min(0xff_ffff) as i32,
            color: v.color,
            texture: v.texture,
        }
    }

    /// Whether any part of a box is in view.
    fn box_test(&mut self, p: &[u32]) {
        let all: Vec<i32> = p.iter().flat_map(|&v| halves(v)).collect();
        let corner = |i: usize| {
            let at: [i32; 3] = std::array::from_fn(|k| {
                i32::from((all[k] + if i >> k & 1 != 0 { all[3 + k] } else { 0 }) as i16)
            });
            Vertex {
                at: transform([at[0], at[1], at[2], ONE], &self.clip),
                ..Vertex::default()
            }
        };
        const FACES: [[usize; 4]; 6] = [
            [0, 1, 3, 2],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 3, 7, 5],
        ];
        self.box_visible = FACES.iter().any(|face| {
            let mut corners = face.map(corner).to_vec();
            for axis in 0..3 {
                for sign in [1, -1] {
                    corners = clip(&corners, axis, sign);
                }
            }
            !corners.is_empty()
        });
    }

    fn words(&mut self) -> Vec<&mut i32> {
        let mut all: Vec<&mut i32> = vec![];
        for m in [
            &mut self.projection,
            &mut self.position,
            &mut self.direction,
            &mut self.texture,
            &mut self.projection_stack,
            &mut self.texture_stack,
        ]
        .into_iter()
        .chain(&mut self.position_stack)
        .chain(&mut self.direction_stack)
        {
            all.extend(m);
        }
        all.extend(&mut self.color);
        all.extend(&mut self.raw_texture);
        all.extend(&mut self.cur_texture);
        all.extend(self.lights.iter_mut().flatten());
        all.extend(&mut self.vertex);
        all.extend(&mut self.position_result);
        all.extend(&mut self.direction_result);
        all
    }

    fn registers(&mut self) -> [&mut u32; 15] {
        let [m0, m1] = &mut self.materials;
        let [l0, l1, l2, l3] = &mut self.light_colors;
        [
            &mut self.packed,
            &mut self.swap_mode,
            &mut self.mode,
            &mut self.texture_params,
            &mut self.palette_base,
            &mut self.next_attr,
            &mut self.attr,
            m0,
            m1,
            l0,
            l1,
            l2,
            l3,
            &mut self.viewport,
            &mut self.primitive,
        ]
    }

    pub fn save(&self, w: &mut Writer) {
        let mut copy = self.clone();
        for v in copy.registers() {
            w.u32(*v);
        }
        for v in copy.words() {
            w.u32(*v as u32);
        }
        w.u32(self.shown_mode);
        w.bytes(&self.shininess);
        w.bytes(&[self.packed_seen as u8, self.irq_mode]);
        w.bytes(&[self.projection_level, self.level]);
        for flag in [self.swapping, self.stack_error, self.odd, self.box_visible] {
            w.bool(flag);
        }
        w.u32(self.params.len() as u32);
        w.u32s(&self.params);
        w.u32(self.waiting.len() as u32);
        for &(command, v) in &self.waiting {
            w.u8(command);
            w.u32(v);
        }
        w.u32(self.strip.len() as u32);
        for v in &self.strip {
            for n in v.at.iter().chain(&v.color).chain(&v.texture) {
                w.u32(*n as u32);
            }
        }
        for list in [&self.building, &*self.polygons] {
            w.u32(list.len() as u32);
            for p in list {
                w.u32s(&[p.attr, p.texture, p.palette, p.corners.len() as u32]);
                for c in &p.corners {
                    for n in [c.x, c.y, c.z, c.w]
                        .iter()
                        .chain(&c.color)
                        .chain(&c.texture)
                    {
                        w.u32(*n as u32);
                    }
                }
            }
        }
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<(), String> {
        let count = |r: &mut Reader, most: usize| {
            let n = r.u32()? as usize;
            if n > most {
                return Err("invalid geometry state".to_string());
            }
            Ok(n)
        };
        for v in self.registers() {
            *v = r.u32()?;
        }
        for v in self.words() {
            *v = r.u32()? as i32;
        }
        self.shown_mode = r.u32()?;
        self.shininess.copy_from_slice(r.bytes(128)?);
        self.packed_seen = usize::from(r.u8()?);
        self.irq_mode = r.u8()? & 3;
        self.projection_level = r.u8()? & 1;
        self.level = r.u8()? & 63;
        for flag in [
            &mut self.swapping,
            &mut self.stack_error,
            &mut self.odd,
            &mut self.box_visible,
        ] {
            *flag = r.bool()?;
        }
        self.params = (0..count(r, 32)?)
            .map(|_| r.u32())
            .collect::<Result<_, _>>()?;
        self.waiting = (0..count(r, 1 << 24)?)
            .map(|_| Ok((r.u8()?, r.u32()?)))
            .collect::<Result<_, String>>()?;
        let nine = |r: &mut Reader| -> Result<[i32; 9], String> {
            let mut all = [0; 9];
            for v in &mut all {
                *v = r.u32()? as i32;
            }
            Ok(all)
        };
        self.strip.clear();
        for _ in 0..count(r, 3)? {
            let [a, b, c, d, red, green, blue, s, t] = nine(r)?;
            self.strip.push(Vertex {
                at: [a, b, c, d],
                color: [red, green, blue],
                texture: [s, t],
            });
        }
        self.polygons = Default::default();
        let shown = std::sync::Arc::make_mut(&mut self.polygons);
        for list in [&mut self.building, shown] {
            list.clear();
            for _ in 0..count(r, MAX_POLYGONS)? {
                let mut p = Polygon {
                    attr: r.u32()?,
                    texture: r.u32()?,
                    palette: r.u32()?,
                    corners: vec![],
                };
                for _ in 0..count(r, 10)? {
                    let [x, y, z, w, red, green, blue, s, t] = nine(r)?;
                    if !(0..=256).contains(&x) || !(0..=192).contains(&y) || w < 1 {
                        return Err("invalid geometry state".into());
                    }
                    p.corners.push(Corner {
                        x,
                        y,
                        fine: [x * 16, y * 16],
                        z,
                        w,
                        color: [red, green, blue],
                        texture: [s, t],
                    });
                }
                list.push(p);
            }
        }
        self.vertices = self.building.iter().map(|p| p.corners.len()).sum();
        self.reclip();
        Ok(())
    }
}

/// A matrix given without its last column, or without its last row either.
fn rows(p: &[u32], width: usize) -> Matrix {
    let mut m = IDENTITY;
    for row in 0..width {
        for column in 0..3 {
            m[row * 4 + column] = p[row * 3 + column] as i32;
        }
    }
    m
}

/// Which side of the polygon through `a`, `b` and `c` the viewer is on, from its sign.
fn volume<T>(a: [T; 3], b: [T; 3], c: [T; 3]) -> T
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Sub<Output = T> + std::ops::Mul<Output = T>,
{
    let u: [T; 3] = std::array::from_fn(|i| a[i] - b[i]);
    let v: [T; 3] = std::array::from_fn(|i| c[i] - b[i]);
    b[0] * (u[1] * v[2] - u[2] * v[1])
        + b[1] * (u[2] * v[0] - u[0] * v[2])
        + b[2] * (u[0] * v[1] - u[1] * v[0])
}

/// Keep the part of a polygon where `sign * v[axis] <= w`.
fn clip(corners: &[Vertex], axis: usize, sign: i64) -> Vec<Vertex> {
    let inside = |v: &Vertex| i64::from(v.at[3]) - sign * i64::from(v.at[axis]);
    if corners.iter().all(|v| inside(v) >= 0) {
        return corners.to_vec();
    }
    let mut out = Vec::with_capacity(corners.len() + 1);
    for (i, a) in corners.iter().enumerate() {
        let b = &corners[(i + 1) % corners.len()];
        let (da, db) = (inside(a), inside(b));
        if da >= 0 {
            out.push(*a);
        }
        if (da >= 0) != (db >= 0) {
            // Always from the inner end, so that neighbours meet exactly.
            let (from, to, near, far) = if da >= 0 {
                (a, b, da, db)
            } else {
                (b, a, db, da)
            };
            let mix = |p: i32, q: i32| {
                let step = (i128::from(q) - i128::from(p)) * i128::from(near);
                p + (step / i128::from(near - far)) as i32
            };
            let mut v = Vertex {
                at: std::array::from_fn(|k| mix(from.at[k], to.at[k])),
                color: std::array::from_fn(|k| mix(from.color[k], to.color[k])),
                texture: std::array::from_fn(|k| mix(from.texture[k], to.texture[k])),
            };
            v.at[axis] = v.at[3] * sign as i32;
            out.push(v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn far_corners_give_the_same_side_as_near_ones() {
        let mut gx = Gx {
            attr: 64, // Front faces only.
            ..Gx::default()
        };
        let corner = |x: i32, y: i32, w: i32| Vertex {
            at: [x, y, 0, w],
            ..Vertex::default()
        };
        for size in [1 << 10, 1 << 18, (1 << 19) - 1, 1 << 19, 1 << 24, i32::MAX] {
            let front = [
                corner(0, size, size),
                corner(0, 0, size),
                corner(size, 0, size),
            ];
            let [a, b, c] = front;
            for (attr, corners, want) in [
                (64, [a, b, c], gx.faces_us(&[a, b, c])),
                (128, [c, b, a], gx.faces_us(&[a, b, c])),
            ] {
                gx.attr = attr;
                assert_eq!(gx.faces_us(&corners), want, "{size}");
            }
            gx.attr = 128;
            let front_drawn_as_back = gx.faces_us(&[a, b, c]);
            gx.attr = 64;
            assert_ne!(gx.faces_us(&[a, b, c]), front_drawn_as_back, "{size}");
        }
    }

    fn triangle(gx: &mut Gx, size: u32) {
        gx.write(0xa4, 0x1f0080); // Attributes: front faces, solid.
        gx.write(0x100, 0);
        for (x, y) in [(0, size), (0, 0), (size, 0)] {
            gx.write(0x8c, x | y << 16);
            gx.write(0x8c, 0);
        }
    }

    #[test]
    fn a_swap_waits_for_vertical_blank_and_holds_later_commands() {
        let mut gx = Gx::default();
        triangle(&mut gx, 0x800);
        assert_eq!(gx.read(0x604), 1 | 3 << 16);
        gx.write(0x140, 0);
        triangle(&mut gx, 0x800);
        assert_eq!(gx.read(0x600) >> 27 & 1, 1);
        assert!(gx.polygons.is_empty());
        gx.swap(1 << 40);
        assert_eq!(gx.polygons.len(), 1);
        assert_eq!(gx.read(0x604), 1 | 3 << 16);
        let c = gx.polygons[0].corners[2];
        assert_eq!((c.x, c.y), (192, 96));
        assert_eq!(c.fine, [192 * 16, 96 * 16]);
    }

    #[test]
    fn packed_commands_take_their_parameters_in_order() {
        let mut gx = Gx::default();
        // Mode, identity, then a move in two parts of the word.
        gx.write(0, 0x111c_1510);
        for v in [1, 0x1000, 0x2000, 0x3000] {
            gx.write(0, v);
        }
        assert_eq!(gx.position[12..15], [0x1000, 0x2000, 0x3000]);
        assert_eq!(gx.read(0x600) >> 8 & 31, 1);
    }

    #[test]
    fn a_restored_matrix_applies_to_the_next_vertex() {
        let mut gx = Gx::default();
        for (at, v) in [(0x40, 2), (0x4c, 5), (0x70, 0x1000), (0x70, 0), (0x70, 0)] {
            gx.write(at, v);
        }
        assert_eq!(gx.read(0x670), 0x1000);
        gx.write(0x50, 5);
        assert_eq!(gx.read(0x670), 0);
    }

    #[test]
    fn culling_and_clipping() {
        let mut gx = Gx::default();
        gx.write(0xa4, 0x1f0040); // Back faces only.
        gx.write(0x100, 0);
        for v in [0x0800_0000, 0, 0x0800] {
            gx.write(0x94, v);
        }
        assert!(gx.building.is_empty());
        // Reaches past the screen: two corners are cut off.
        triangle(&mut gx, 0x1800);
        let p = &gx.building[0];
        assert_eq!(p.corners.len(), 5);
        assert!(p.corners.iter().all(|c| c.x <= 256 && c.y >= 0));
    }

    #[test]
    fn a_state_resumes_mid_command() {
        let mut gx = Gx::default();
        triangle(&mut gx, 0x800);
        gx.write(0, 0x1c);
        gx.write(0, 5);
        let mut w = Writer::new();
        gx.save(&mut w);
        let mut other = Gx::default();
        let mut r = Reader::new(&w.bytes);
        other.load(&mut r).unwrap();
        r.finish().unwrap();
        other.mode = 1;
        other.write(0, 6);
        other.write(0, 7);
        assert_eq!(other.position[12..15], [5, 6, 7]);
        assert_eq!(other.building.len(), 1);
    }
}
