//! [`Renderer`] with OpenGL: ES 3.0 on Android and Linux, 3.3 on Windows.
//!
//! It follows `raster.rs`, with these differences. Corners lie between the
//! console's pixels, not on them. Where surfaces blend over nothing, colors are
//! mixed by weight. Outlines are found before the translucent polygons are
//! drawn, and "equal" depth also takes what is nearer.
//!
//! Textures are read straight from a copy of video memory, so there is nothing
//! to decode or to keep.
//!
//! A program that sets the depth itself has to color what is hidden, too. So the
//! chip works out the depth where it can. By w it cannot, but it can do 1 -
//! near / w, which has the same order: see [`near`].
//!
//! The stencil has the polygon number in its low six bits, [`GLASS`] when a
//! translucent polygon was last, and [`SHADOW`] where a shadow may fall.
use glow::{Context as Gl, HasContext, PixelPackData, PixelUnpackData};

use crate::{
    accel::{Renderer, Work},
    glcontext::Context,
    gx::{Corner, Polygon, widen},
    raster::{HEIGHT, Pixel, WIDTH},
};

const GLASS: i32 = 0x40;
const SHADOW: i32 = 0x80;
/// Everything in the stencil but the shadow.
const NUMBER: u32 = 0x7f;

/// The copies of texture and palette memory, two bytes in a dot: bytes in a
/// row, rows.
const IMAGES: (usize, usize) = (2048, 256);
const PALETTES: (usize, usize) = (512, 192);
/// Rows compared and sent at once.
const ROWS: usize = 32;

/// A corner, as the graphics chip gets it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    at: [f32; 4],
    color: [f32; 3],
    texel: [f32; 2],
    /// The polygon's attributes, texture and palette.
    info: [u32; 3],
}

/// What a batch has in common.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Kind {
    how: How,
    number: i32,
    /// Only on a surface at the same depth.
    equal: bool,
    /// A translucent polygon that hides what is behind it.
    hides: bool,
    /// It has solid dots, and others.
    solid: bool,
    clear: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    Plain,
    /// Where a shadow may fall, and the shadow.
    Mask,
    Shadow,
}

impl Kind {
    fn new(p: &Polygon, shadows: bool) -> Self {
        let number = (p.attr >> 24 & 63) as i32;
        let how = match (p.attr >> 4 & 3, number) {
            (3, 0) => How::Mask,
            (3, _) => How::Shadow,
            _ => How::Plain,
        };
        let mixed = matches!(p.texture >> 26 & 7, 1 | 6);
        let full = matches!(p.alpha(), 0 | 31);
        let clear = !full || mixed;
        Self {
            how,
            // Only shadows ask for the number of a solid polygon.
            number: if clear || shadows { number } else { 0 },
            equal: p.attr & 1 << 14 != 0,
            hides: p.attr & 1 << 11 != 0,
            solid: full,
            clear,
        }
    }
}

const VERTEX: &str = "
layout(location = 0) in vec4 at;
layout(location = 1) in vec3 color;
layout(location = 2) in vec2 texel;
layout(location = 3) in uvec3 info;
out vec3 v_color;
out vec2 v_texel;
flat out uvec3 v_info;
void main() {
    gl_Position = at;
    v_color = color;
    v_texel = texel;
    v_info = info;
}";

/// A program for a whole picture.
const WHOLE: &str = "
void main() {
    gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0);
}";

/// Reads the copies of video memory.
const READ: &str = "
uniform highp usampler2D images;
uniform highp usampler2D palettes;
// Two bytes, from an even place.
int pair(int at) {
    at = at >> 1 & 0x3ffff;
    return int(texelFetch(images, ivec2(at & 1023, at >> 10), 0).r);
}
int image(int at) {
    return pair(at) >> ((at & 1) * 8) & 255;
}
ivec3 color5(int c) {
    ivec3 v = ivec3(c, c >> 5, c >> 10) & 31;
    return v * 2 + ivec3(notEqual(v, ivec3(0)));
}
ivec3 entry(int at) {
    if (at >= 0x18000) return ivec3(0);
    at >>= 1;
    return color5(int(texelFetch(palettes, ivec2(at & 255, at >> 8), 0).r));
}";

/// The picture's parts: the color with its weight already in, and how much
/// covers what was there; that weight, and what blending dropped, in 32nds; the
/// number, and where fog is off.
const PARTS: &str = "
layout(location = 0) out vec4 out_color;
layout(location = 1) out vec4 out_weight;
layout(location = 2) out vec4 out_about;
";

const DRAW: &str = "
in vec3 v_color;
in vec2 v_texel;
flat in uvec3 v_info;
uniform int control;
uniform int least_alpha;
uniform ivec3 toon[32];
#ifdef DEPTH
uniform bool by_w;
uniform float near;
uniform float nearer;
#endif
// 0: every dot, for the shape only. 1: solid ones. 2: the others.
uniform int only;
int wrap(int v, int size, int shift) {
    int params = int(v_info.y);
    if ((params >> (16 + shift) & 1) == 0) return clamp(v, 0, size - 1);
    int at = v & (size - 1);
    return (params >> (18 + shift) & 1) != 0 && (v & size) != 0 ? size - 1 - at : at;
}
ivec4 indexed(int index, int palette) {
    bool clear = index == 0 && (v_info.y >> 29 & 1u) != 0u;
    return ivec4(entry(palette + index * 2), clear ? 0 : 31);
}
ivec4 block(int x, int y, int base, int width, int palette) {
    int at = base + (y / 4 * (width / 4) + x / 4) * 4;
    int index = image(at + y % 4) >> (x % 4 * 2) & 3;
    int about = 0x20000 + (at & 0x1ffff) / 2 + ((at & 0x40000) != 0 ? 0x10000 : 0);
    about = pair(about);
    palette += (about & 0x3fff) * 4;
    int mode = about >> 14;
    if (index < 2 || index == 2 && (mode & 1) == 0 || index == 3 && mode == 2)
        return ivec4(entry(palette + index * 2), 31);
    if (index == 3 && mode != 3) return ivec4(0);
    ivec3 p = entry(palette), q = entry(palette + 2);
    if (mode == 1) return ivec4((p + q) / 2, 31);
    return ivec4((index == 2 ? p * 5 + q * 3 : p * 3 + q * 5) / 8, 31);
}
ivec4 texel(int format) {
    int params = int(v_info.y);
    int base = (params & 0xffff) * 8;
    int palette = int(v_info.z) * (format == 2 ? 8 : 16);
    int width = 8 << (params >> 20 & 7), height = 8 << (params >> 23 & 7);
    ivec2 st = ivec2(floor(v_texel)) >> 4;
    int x = wrap(st.x, width, 0), y = wrap(st.y, height, 1);
    int at = y * width + x;
    if (format == 1) {
        int v = image(base + at), a = v >> 5;
        return ivec4(entry(palette + (v & 31) * 2), a * 4 + a / 2);
    }
    if (format == 2) return indexed(image(base + at / 4) >> (at % 4 * 2) & 3, palette);
    if (format == 3) return indexed(image(base + at / 2) >> (at % 2 * 4) & 15, palette);
    if (format == 4) return indexed(image(base + at), palette);
    if (format == 5) return block(x, y, base, width, palette);
    if (format == 6) {
        int v = image(base + at);
        return ivec4(entry(palette + (v & 7) * 2), v >> 3);
    }
    int c = pair(base + at * 2);
    return ivec4(color5(c), (c & 0x8000) != 0 ? 31 : 0);
}
void main() {
#ifdef DEPTH
    float depth = by_w ? 1.0 / gl_FragCoord.w / 16777216.0 : gl_FragCoord.z;
    depth -= nearer;
    // What the chip works out may differ in the last bits.
    if (near > 0.0) depth = 1.0 - near / max(depth, near) - (nearer > 0.0 ? 2.0 / 16777216.0 : 0.0);
    gl_FragDepth = clamp(depth, 0.0, 1.0);
#endif
    // In this order: the Android emulator numbers them as they are first used.
    out_color = vec4(0.0);
    out_weight = vec4(0.0);
    out_about = vec4(0.0);
    if (only == 0) return;
    int attr = int(v_info.x);
    int mode = attr >> 4 & 3;
    ivec3 light = clamp(ivec3(v_color + 0.5), 0, 63), add = ivec3(0);
    int alpha = attr >> 16 & 31;
    if (alpha == 0) alpha = 31;
    if (mode == 2) {
        ivec3 t = toon[light.r >> 1];
        if ((control & 2) != 0) { light = light.rrr; add = t; } else light = t;
    }
    int format = int(v_info.y >> 26 & 7u);
    if ((control & 1) != 0 && format != 0) {
        ivec4 t = texel(format);
        if ((mode & 1) != 0) {
            if (t.a == 31) light = t.rgb;
            else if (t.a != 0) light = (t.rgb * t.a + light * (31 - t.a)) / 32;
        } else {
            light = ((t.rgb + 1) * (light + 1) - 1) / 64;
            alpha = ((t.a + 1) * (alpha + 1) - 1) / 32;
        }
    }
    light = min(light + add, 63);
    if (alpha <= least_alpha || (only == 1) != (alpha == 31)) discard;
    float covers = float(alpha + 1) / 32.0;
    out_color = vec4(vec3(light) / 63.0, covers);
    // The console drops what is left of a whole color each time it blends.
    float dropped = only == 2 && (control & 8) != 0 ? 1.0 / 32.0 / covers : 0.0;
    out_weight = vec4(1.0, dropped, 0.0, covers);
    out_about = vec4(float(attr >> 24 & 63) / 63.0, 0.0, 0.0, (attr & 0x8000) != 0 ? 0.0 : 1.0);
}";

/// Where the picture behind everything has this dot, in texture memory.
const BEHIND: &str = "
uniform int scale;
uniform ivec2 from;
int behind() {
    ivec2 p = (ivec2(gl_FragCoord.xy) / scale + from) & 255;
    return (p.y * 256 + p.x) * 2;
}";

/// That picture and its depths.
const REAR: &str = "
uniform float number;
uniform float near;
void main() {
    int at = behind();
    int c = pair(0x40000 + at);
    int z = pair(0x60000 + at);
    float there = (c & 0x8000) != 0 ? 1.0 : 0.0;
    out_color = vec4(vec3(color5(c)) / 63.0 * there, there);
    out_weight = vec4(there, 0.0, 0.0, 1.0);
    out_about = vec4(number, 0.0, 0.0, (z & 0x8000) != 0 ? 0.0 : 1.0);
    z &= 0x7fff;
    float depth = float(z * 0x200 + (z == 0x7fff ? 0x1ff : 0)) / 16777216.0;
    gl_FragDepth = near > 0.0 ? 1.0 - near / max(depth, near) : depth;
}";

/// Marks the dots of a solid polygon that is in front of another one.
const EDGES: &str = "
out vec4 out_color;
uniform sampler2D about;
uniform sampler2D depths;
uniform int scale;
uniform ivec3 edges[8];
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy), size = textureSize(about, 0);
    float number = texelFetch(about, at, 0).r, depth = texelFetch(depths, at, 0).r;
    out_color = vec4(0.0);
    for (int i = 0; i < 4; i++) {
        ivec2 to = at + (i < 2 ? ivec2(i * 2 - 1, 0) : ivec2(0, i * 2 - 5)) * scale;
        if (any(lessThan(to, ivec2(0))) || any(greaterThanEqual(to, size))) continue;
        if (texelFetch(about, to, 0).r != number && depth < texelFetch(depths, to, 0).r)
            out_color = vec4(vec3(edges[int(number * 63.0 + 0.5) >> 3]) / 63.0, 1.0);
    }
}";

/// The finished picture, as bytes of a [`Pixel`].
const FINISH: &str = "
out vec4 out_color;
uniform sampler2D colors;
uniform sampler2D weights;
uniform sampler2D about;
uniform sampler2D depths;
uniform sampler2D marks;
uniform int control;
uniform ivec3 rear;
uniform ivec4 tint;
uniform int offset;
uniform float near;
uniform int density[32];
void main() {
    ivec2 at = ivec2(gl_FragCoord.xy);
    vec4 c = texelFetch(colors, at, 0);
    vec2 sums = texelFetch(weights, at, 0).rg;
    float weight = sums.r;
    // On average half of one, each time. Over nothing it takes the color whole.
    float dropped = weight > 0.99 ? sums.g * 32.0 * 0.47 : 0.0;
    ivec3 color = rear;
    if (weight > 0.0) color = ivec3(max(min(c.rgb / weight, 1.0) * 63.0 - dropped, 0.0) + 0.5);
    else if ((control & 0x4000) != 0) {
        // Fog shows the color of what is transparent.
        color = color5(pair(0x40000 + behind()));
    }
    int alpha = max(int(c.a * 32.0 + 0.5) - 1, 0);
    if ((control & 32) != 0) {
        vec4 mark = texelFetch(marks, at, 0);
        if (mark.a > 0.5) color = ivec3(mark.rgb * 63.0 + 0.5);
    }
    if ((control & 128) != 0 && texelFetch(about, at, 0).a < 0.5) {
        float there = texelFetch(depths, at, 0).r;
        if (near > 0.0) there = min(near / max(1.0 - there, near), 1.0);
        int depth = int(there * 32768.0);
        int size = max(0x400 >> (control >> 8 & 15), 1);
        int past = min(depth, 32767) - offset + 32768 * size;
        int i = past / size - 32768 - 1, part = past % size;
        int amount = (density[clamp(i, 0, 31)] * (size - part) + density[clamp(i + 1, 0, 31)] * part) / size;
        if (amount >= 127) amount = 128;
        alpha = (tint.a * amount + alpha * (128 - amount)) / 128;
        if ((control & 64) == 0) color = (tint.rgb * amount + color * (128 - amount)) / 128;
    }
    out_color = vec4(vec3(color), float(alpha)) / 255.0;
}";

/// Textures of one size, with their frame buffer.
struct Target {
    buffer: glow::Framebuffer,
    textures: Vec<glow::Texture>,
}

/// The program for polygons, and where its uniforms that change within a
/// picture are.
struct Draw {
    program: glow::Program,
    only: Option<glow::UniformLocation>,
    nearer: Option<glow::UniformLocation>,
}

struct Programs {
    /// Without a depth of its own, and with it.
    draw: [Draw; 2],
    rear: glow::Program,
    edges: glow::Program,
    finish: glow::Program,
}

pub struct Hard {
    // Its functions go before the context they are from.
    gl: Gl,
    scale: usize,
    programs: Programs,
    /// What [`near`] gives for this picture.
    near: f32,
    corners: (glow::VertexArray, glow::Buffer),
    /// For programs that make their own corners.
    nothing: glow::VertexArray,
    /// The three [`PARTS`], depth and stencil.
    parts: Target,
    marks: Target,
    finished: Target,
    images: glow::Texture,
    palettes: glow::Texture,
    /// What those two have.
    sent: [Vec<u8>; 2],
    vertices: Vec<Vertex>,
    batches: Vec<(Kind, std::ops::Range<usize>)>,
    _context: Context,
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: only used on `Vertex`, which has no gaps.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), size_of_val(v)) }
}

/// Compile a program. The parts it uses go before it.
unsafe fn program(gl: &Gl, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let head = if gl.version().is_embedded {
        "#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp sampler2D;\n"
    } else {
        "#version 330 core\n"
    };
    unsafe {
        let program = gl.create_program()?;
        for (kind, text) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind)?;
            let read = if text.contains("pair(") { READ } else { "" };
            let behind = if text.contains("behind(") { BEHIND } else { "" };
            let parts = if text.contains("out_weight") {
                PARTS
            } else {
                ""
            };
            gl.shader_source(shader, &format!("{head}{read}{behind}{parts}{text}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(format!(
                    "the graphics chip refuses a program: {}",
                    gl.get_shader_info_log(shader)
                ));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(format!(
                "the graphics chip refuses a program: {}",
                gl.get_program_info_log(program)
            ));
        }
        gl.use_program(Some(program));
        let places = [
            ("images", 0),
            ("palettes", 1),
            ("colors", 2),
            ("weights", 3),
            ("about", 4),
            ("depths", 5),
            ("marks", 6),
        ];
        for (name, unit) in places {
            gl.uniform_1_i32(gl.get_uniform_location(program, name).as_ref(), unit);
        }
        Ok(program)
    }
}

/// An empty texture, read dot by dot.
unsafe fn texture(gl: &Gl, w: usize, h: usize, format: u32) -> Result<glow::Texture, String> {
    let (order, kind) = match format {
        glow::DEPTH24_STENCIL8 => (glow::DEPTH_STENCIL, glow::UNSIGNED_INT_24_8),
        glow::R16UI => (glow::RED_INTEGER, glow::UNSIGNED_SHORT),
        _ => (glow::RGBA, glow::UNSIGNED_BYTE),
    };
    unsafe {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            format as i32,
            w as i32,
            h as i32,
            0,
            order,
            kind,
            PixelUnpackData::Slice(None),
        );
        for (name, v) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_MAX_LEVEL, 0),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, v as i32);
        }
        Ok(texture)
    }
}

impl Target {
    unsafe fn new(gl: &Gl, w: usize, h: usize, formats: &[u32]) -> Result<Self, String> {
        unsafe {
            let buffer = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
            let mut textures = vec![];
            let mut places = vec![];
            for (i, &format) in formats.iter().enumerate() {
                let texture = texture(gl, w, h, format)?;
                textures.push(texture);
                let place = if format == glow::DEPTH24_STENCIL8 {
                    glow::DEPTH_STENCIL_ATTACHMENT
                } else {
                    places.push(glow::COLOR_ATTACHMENT0 + i as u32);
                    places[i]
                };
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    place,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
            }
            gl.draw_buffers(&places);
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                || gl.get_error() != glow::NO_ERROR
            {
                return Err("the graphics chip has too little memory".into());
            }
            Ok(Self { buffer, textures })
        }
    }
}

fn half(io: &[u8], at: usize) -> i32 {
    i32::from(u16::from_le_bytes([io[at], io[at + 1]]))
}

fn color(c: i32) -> [i32; 3] {
    [0, 5, 10].map(|shift| widen(c >> shift & 31))
}

impl Hard {
    pub fn new(scale: usize) -> Result<Self, String> {
        let context = Context::new()?;
        // SAFETY: the context is current, here and in every method: there is
        // one at a time, and it stays on the thread that made it.
        unsafe {
            let gl = Gl::from_loader_function_cstr(|name| context.proc(name));
            let v = gl.version();
            if (v.major, v.minor) < if v.is_embedded { (3, 0) } else { (3, 3) } {
                return Err(format!(
                    "the graphics chip has only OpenGL {}.{}",
                    v.major, v.minor
                ));
            }
            let (w, h) = (WIDTH * scale, HEIGHT * scale);
            let draw = |head: &str| {
                let program = program(&gl, VERTEX, &format!("{head}{DRAW}"))?;
                Ok::<_, String>(Draw {
                    program,
                    only: gl.get_uniform_location(program, "only"),
                    nearer: gl.get_uniform_location(program, "nearer"),
                })
            };
            let programs = Programs {
                draw: [draw("")?, draw("\n#define DEPTH\n")?],
                rear: program(&gl, WHOLE, REAR)?,
                edges: program(&gl, WHOLE, EDGES)?,
                finish: program(&gl, WHOLE, FINISH)?,
            };
            gl.active_texture(glow::TEXTURE0);
            const RGBA: u32 = glow::RGBA8;
            let parts = Target::new(&gl, w, h, &[RGBA, RGBA, RGBA, glow::DEPTH24_STENCIL8])?;
            let marks = Target::new(&gl, w, h, &[RGBA])?;
            let finished = Target::new(&gl, w, h, &[RGBA])?;
            // The chip copies the finished picture here, while others work. It
            // stays bound.
            let copy = gl.create_buffer()?;
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(copy));
            let size = (w * h * size_of::<Pixel>()) as i32;
            gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, size, glow::STREAM_READ);
            let images = texture(&gl, IMAGES.0 / 2, IMAGES.1, glow::R16UI)?;
            let palettes = texture(&gl, PALETTES.0 / 2, PALETTES.1, glow::R16UI)?;

            let corners = (gl.create_vertex_array()?, gl.create_buffer()?);
            gl.bind_vertex_array(Some(corners.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners.1));
            let size = size_of::<Vertex>() as i32;
            for (i, n, at) in [(0, 4, 0), (1, 3, 16), (2, 2, 28)] {
                gl.enable_vertex_attrib_array(i);
                gl.vertex_attrib_pointer_f32(i, n, glow::FLOAT, false, size, at);
            }
            gl.enable_vertex_attrib_array(3);
            gl.vertex_attrib_pointer_i32(3, 3, glow::UNSIGNED_INT, size, 36);
            let nothing = gl.create_vertex_array()?;

            gl.disable(glow::DITHER);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.viewport(0, 0, w as i32, h as i32);
            Ok(Self {
                near: 0.0,
                gl,
                scale,
                programs,
                corners,
                nothing,
                parts,
                marks,
                finished,
                images,
                palettes,
                sent: [
                    vec![0; IMAGES.0 * IMAGES.1],
                    vec![0; PALETTES.0 * PALETTES.1],
                ],
                vertices: vec![],
                batches: vec![],
                _context: context,
            })
        }
    }

    /// Send what changed in texture memory. Empty copies are sent at first.
    unsafe fn send(&mut self, work: &Work) {
        let copies = [
            (self.images, IMAGES.0, work.images),
            (self.palettes, PALETTES.0, work.palettes),
        ];
        for (unit, ((texture, w, new), sent)) in copies.into_iter().zip(&mut self.sent).enumerate()
        {
            let gl = &self.gl;
            unsafe {
                gl.active_texture(glow::TEXTURE0 + unit as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                for (i, (new, sent)) in new
                    .chunks(w * ROWS)
                    .zip(sent.chunks_mut(w * ROWS))
                    .enumerate()
                {
                    if new != sent || self.vertices.capacity() == 0 {
                        sent.copy_from_slice(new);
                        gl.tex_sub_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            0,
                            (i * ROWS) as i32,
                            (w / 2) as i32,
                            (new.len() / w) as i32,
                            glow::RED_INTEGER,
                            glow::UNSIGNED_SHORT,
                            PixelUnpackData::Slice(Some(new)),
                        );
                    }
                }
            }
        }
    }

    /// Sort the polygons as [`crate::raster`] does, into batches.
    fn collect(&mut self, work: &Work) {
        self.vertices.clear();
        self.vertices.reserve(1);
        self.batches.clear();
        let order = crate::raster::in_order(work.polygons, work.mode);
        self.near = near(work);
        let shadows = order.iter().any(|p| p.attr >> 4 & 3 == 3);
        for p in order {
            let start = self.vertices.len();
            triangles(p, self.near, &mut self.vertices);
            let end = self.vertices.len();
            let kind = Kind::new(p, shadows);
            match self.batches.last_mut() {
                Some((last, range)) if *last == kind => range.end = end,
                _ => self.batches.push((kind, start..end)),
            }
        }
    }

    /// Set the uniform `name` of the program in use.
    unsafe fn numbers(&self, program: glow::Program, name: &str, v: &[i32]) {
        unsafe {
            let at = self.gl.get_uniform_location(program, name);
            match v.len() {
                1 | 32 => self.gl.uniform_1_i32_slice(at.as_ref(), v),
                2 => self.gl.uniform_2_i32_slice(at.as_ref(), v),
                4 => self.gl.uniform_4_i32_slice(at.as_ref(), v),
                _ => self.gl.uniform_3_i32_slice(at.as_ref(), v),
            }
        }
    }

    /// The uniforms of [`BEHIND`].
    unsafe fn behind(&self, program: glow::Program, work: &Work) {
        let from = [0x356, 0x357].map(|at| i32::from(work.io[at]));
        unsafe {
            self.numbers(program, "scale", &[self.scale as i32]);
            self.numbers(program, "from", &from);
        }
    }

    unsafe fn send_near(&self, program: glow::Program) {
        unsafe {
            let at = self.gl.get_uniform_location(program, "near");
            self.gl.uniform_1_f32(at.as_ref(), self.near);
        }
    }

    unsafe fn clear(&self, work: &Work) {
        let gl = &self.gl;
        let rear = half(work.io, 0x350) | half(work.io, 0x352) << 16;
        let alpha = rear >> 16 & 31;
        let number = rear >> 24 & 63;
        let there = if alpha > 0 { 1.0 } else { 0.0 };
        let [r, g, b] = color(rear).map(|c| c as f32 / 63.0 * there);
        let far = half(work.io, 0x354) & 0x7fff;
        let far = far * 0x200 + if far == 0x7fff { 0x1ff } else { 0 };
        let mut far = far as f32 / 16_777_216.0;
        if self.near > 0.0 {
            far = 1.0 - self.near / far.max(self.near);
        }
        let fogless = if rear & 0x8000 != 0 { 0.0 } else { 1.0 };
        unsafe {
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.stencil_mask(0xff);
            gl.disable(glow::BLEND);
            let covers = there * (alpha + 1) as f32 / 32.0;
            gl.clear_buffer_f32_slice(glow::COLOR, 0, &[r, g, b, covers]);
            gl.clear_buffer_f32_slice(glow::COLOR, 1, &[there, 0.0, 0.0, 1.0]);
            let about = [number as f32 / 63.0, 0.0, 0.0, fogless];
            gl.clear_buffer_f32_slice(glow::COLOR, 2, &about);
            gl.clear_buffer_depth_stencil(glow::DEPTH_STENCIL, 0, far, number);
            if half(work.io, 0x60) & 0x4000 != 0 {
                let program = self.programs.rear;
                gl.use_program(Some(program));
                self.behind(program, work);
                let at = gl.get_uniform_location(program, "number");
                gl.uniform_1_f32(at.as_ref(), number as f32 / 63.0);
                self.send_near(program);
                gl.enable(glow::DEPTH_TEST);
                gl.depth_func(glow::ALWAYS);
                gl.disable(glow::STENCIL_TEST);
                gl.bind_vertex_array(Some(self.nothing));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }
        }
    }

    unsafe fn batches(&self, work: &Work) {
        let gl = &self.gl;
        let control = half(work.io, 0x60);
        let mut masking = false;
        let mut outlined = control & 32 == 0;
        // Which program is in use.
        let mut using = None;
        unsafe {
            gl.bind_vertex_array(Some(self.corners.0));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.corners.1));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&self.vertices), glow::STREAM_DRAW);
            for (kind, range) in &self.batches {
                if kind.clear && !outlined {
                    outlined = true;
                    self.outline(work);
                    using = None;
                }
                let sets_depth = kind.equal || work.mode & 2 != 0 && self.near == 0.0;
                let program = &self.programs.draw[usize::from(sets_depth)];
                if using != Some(sets_depth) {
                    using = Some(sets_depth);
                    self.prepare(work, control, program.program);
                }
                let draw = |only: i32| {
                    gl.uniform_1_i32(program.only.as_ref(), only);
                    gl.draw_arrays(glow::TRIANGLES, range.start as i32, range.len() as i32);
                };
                let show = |on: bool| gl.color_mask(on, on, on, on);
                let nearer = if kind.equal { 0x200 as f32 } else { 0.0 };
                gl.uniform_1_f32(program.nearer.as_ref(), nearer / 16_777_216.0);
                let test = if kind.equal { glow::LEQUAL } else { glow::LESS };
                gl.depth_func(test);
                if kind.how == How::Mask {
                    show(false);
                    gl.depth_mask(false);
                    gl.disable(glow::BLEND);
                    gl.stencil_mask(SHADOW as u32);
                    if !masking {
                        gl.clear_buffer_i32_slice(glow::STENCIL, 0, &[0]);
                    }
                    masking = true;
                    gl.stencil_func(glow::ALWAYS, SHADOW, 0xff);
                    gl.stencil_op(glow::KEEP, glow::REPLACE, glow::KEEP);
                    draw(0);
                    continue;
                }
                masking = false;
                let mut within = 0;
                if kind.how == How::Shadow {
                    // None on the polygon that throws it, and one only.
                    within = SHADOW;
                    show(false);
                    gl.depth_mask(false);
                    gl.depth_func(glow::ALWAYS);
                    gl.disable(glow::BLEND);
                    gl.stencil_mask(SHADOW as u32);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::ZERO);
                    for number in [kind.number, kind.number | GLASS] {
                        gl.stencil_func(glow::EQUAL, number, NUMBER);
                        draw(0);
                    }
                    gl.depth_func(test);
                }
                show(true);
                gl.stencil_mask(NUMBER);
                gl.stencil_op(glow::KEEP, glow::KEEP, glow::REPLACE);
                if kind.solid {
                    gl.disable(glow::BLEND);
                    gl.depth_mask(true);
                    let rule = if within != 0 {
                        glow::EQUAL
                    } else {
                        glow::ALWAYS
                    };
                    gl.stencil_func(rule, within | kind.number, within as u32);
                    draw(1);
                }
                if kind.clear {
                    gl.enable(glow::BLEND);
                    gl.depth_mask(kind.hides);
                    let number = within | GLASS | kind.number;
                    if within != 0 {
                        gl.stencil_func(glow::EQUAL, number, SHADOW as u32);
                    } else {
                        gl.stencil_func(glow::NOTEQUAL, number, NUMBER);
                    }
                    draw(2);
                }
            }
            if !outlined {
                self.outline(work);
            }
        }
    }

    /// The program and settings for polygons.
    unsafe fn prepare(&self, work: &Work, control: i32, program: glow::Program) {
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.parts.buffer));
            gl.bind_vertex_array(Some(self.corners.0));
            gl.use_program(Some(program));
            self.numbers(program, "control", &[control]);
            let least = if control & 4 != 0 {
                i32::from(work.io[0x340] & 31)
            } else {
                0
            };
            self.numbers(program, "least_alpha", &[least]);
            let toon: Vec<i32> = (0..32)
                .flat_map(|i| color(half(work.io, 0x380 + i * 2)))
                .collect();
            self.numbers(program, "toon", &toon);
            self.numbers(program, "by_w", &[i32::from(work.mode & 2 != 0)]);
            self.send_near(program);
            gl.enable(glow::DEPTH_TEST);
            gl.enable(glow::STENCIL_TEST);
            // The one that covers most tells the alpha.
            gl.blend_equation_separate(glow::FUNC_ADD, glow::MAX);
            let (new, old) = if control & 8 != 0 {
                (glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA)
            } else {
                (glow::ONE, glow::ZERO)
            };
            gl.blend_func_separate(new, old, glow::ONE, glow::ONE);
        }
    }

    /// Run a program on a whole picture that has no depths.
    unsafe fn whole(&self, target: &Target) {
        let gl = &self.gl;
        unsafe {
            let read = self.parts.textures.iter().zip(2..);
            for (&texture, unit) in read.chain([(&self.marks.textures[0], 6)]) {
                gl.active_texture(glow::TEXTURE0 + unit);
                let texture = (texture != target.textures[0]).then_some(texture);
                gl.bind_texture(glow::TEXTURE_2D, texture);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.buffer));
            gl.bind_vertex_array(Some(self.nothing));
            gl.color_mask(true, true, true, true);
            for test in [glow::BLEND, glow::DEPTH_TEST, glow::STENCIL_TEST] {
                gl.disable(test);
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

    unsafe fn outline(&self, work: &Work) {
        let program = self.programs.edges;
        let edges: Vec<i32> = (0..8)
            .flat_map(|i| color(half(work.io, 0x330 + i * 2)))
            .collect();
        unsafe {
            self.gl.use_program(Some(program));
            self.numbers(program, "scale", &[self.scale as i32]);
            self.numbers(program, "edges", &edges);
            self.whole(&self.marks);
        }
    }

    unsafe fn finish_picture(&self, work: &Work) {
        let (gl, io, program) = (&self.gl, work.io, self.programs.finish);
        let (w, h) = (WIDTH * self.scale, HEIGHT * self.scale);
        let [r, g, b] = color(half(io, 0x358));
        let density: Vec<i32> = io[0x360..0x380]
            .iter()
            .map(|v| i32::from(v & 127))
            .collect();
        unsafe {
            gl.use_program(Some(program));
            self.numbers(program, "control", &[half(io, 0x60)]);
            self.numbers(program, "rear", &color(half(io, 0x350)));
            self.numbers(program, "tint", &[r, g, b, half(io, 0x35a) & 31]);
            self.numbers(program, "offset", &[half(io, 0x35c) & 0x7fff]);
            self.numbers(program, "density", &density);
            self.send_near(program);
            self.behind(program, work);
            self.whole(&self.finished);
            gl.read_pixels(
                0,
                0,
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                PixelPackData::BufferOffset(0),
            );
            // Or it may not begin.
            gl.flush();
        }
    }
}

impl Renderer for Hard {
    fn start(&mut self, work: &Work) {
        // SAFETY: as in `new`.
        unsafe {
            self.send(work);
            self.collect(work);
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.parts.buffer));
            self.clear(work);
            self.batches(work);
            self.finish_picture(work);
        }
    }

    fn finish(&mut self, out: &mut [Pixel]) {
        assert_eq!(out.len(), WIDTH * HEIGHT * self.scale * self.scale);
        let (gl, size) = (&self.gl, size_of_val(out));
        // SAFETY: as in `new`. The buffer has this size, and `Pixel` is four
        // bytes, of which any will do.
        unsafe {
            let from =
                gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, size as i32, glow::MAP_READ_BIT);
            // It is null if the chip was lost: then the last picture stays.
            if !from.is_null() {
                std::ptr::copy_nonoverlapping(from, out.as_mut_ptr().cast(), size);
                gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            }
        }
    }
}

/// The furthest w may be this many times the nearest for the chip to work out
/// the depth. Steps far away are then about as fine as the console's.
const RANGE: i32 = 1024;

/// For [`Work`] that is sorted by w: a little less than the nearest w, in
/// 2^24ths. 0 when the depth is z, or w and the program has to set it.
fn near(work: &Work) -> f32 {
    let all = || work.polygons.iter().flat_map(|p| &p.corners).map(|c| c.w);
    match (all().min(), all().max()) {
        (Some(near), Some(far)) if work.mode & 2 != 0 && near > 0 && far / near < RANGE => {
            near as f32 * 0.999 / 16_777_216.0
        }
        _ => 0.0,
    }
}

/// Cut a polygon up. One without an inside becomes lines a pixel wide, and so
/// does the outline of a wire frame.
fn triangles(p: &Polygon, near: f32, out: &mut Vec<Vertex>) {
    let place = |c: &Corner| c.fine.map(|v| v as f32 / 16.0);
    let vertex = |c: &Corner, [x, y]: [f32; 2]| {
        let w = c.w as f32;
        Vertex {
            at: [
                (x / (WIDTH / 2) as f32 - 1.0) * w,
                // The first line is at the bottom, and read back first.
                (y / (HEIGHT / 2) as f32 - 1.0) * w,
                if near > 0.0 {
                    w - near * 33_554_432.0
                } else {
                    (c.z as f32 / 8_388_608.0 - 1.0) * w
                },
                w,
            ],
            color: c.color.map(|v| v as f32),
            texel: c.texture.map(|v| v as f32),
            info: [p.attr, p.texture, p.palette],
        }
    };
    let next = |i: usize| &p.corners[(i + 1) % p.corners.len()];
    let area: i64 = (0..p.corners.len())
        .map(|i| {
            (
                p.corners[i].fine.map(i64::from),
                next(i).fine.map(i64::from),
            )
        })
        .map(|([a, b], [c, d])| a * d - b * c)
        .sum();
    if p.alpha() != 0 && area != 0 {
        let all: Vec<Vertex> = p.corners.iter().map(|c| vertex(c, place(c))).collect();
        for pair in all[1..].windows(2) {
            out.extend([all[0], pair[0], pair[1]]);
        }
        return;
    }
    for (i, a) in p.corners.iter().enumerate() {
        let b = next(i);
        let ([ax, ay], [bx, by]) = (place(a), place(b));
        let (dx, dy) = (bx - ax, by - ay);
        let long = dx.hypot(dy);
        // Half a pixel along the line and across it.
        let (dx, dy) = if long > 0.0 {
            (dx / long / 2.0, dy / long / 2.0)
        } else {
            (0.5, 0.0)
        };
        let corner = |c: &Corner, x: f32, y: f32, along: f32, across: f32| {
            let x = x + 0.5 + dx * along - dy * across;
            let y = y + 0.5 + dy * along + dx * across;
            vertex(c, [x, y])
        };
        let [p, q, r, s] = [
            corner(a, ax, ay, -1.0, -1.0),
            corner(a, ax, ay, -1.0, 1.0),
            corner(b, bx, by, 1.0, -1.0),
            corner(b, bx, by, 1.0, 1.0),
        ];
        out.extend([p, q, r, r, q, s]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accel::Fine, raster::Raster};

    /// Numbers that only look random.
    struct Dice(u32);

    impl Dice {
        fn roll(&mut self, below: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) % below
        }
    }

    /// An upright rectangle, which has the same pixels at any size.
    fn rectangle(dice: &mut Dice, attr: u32, texture: u32) -> Polygon {
        let (x, y) = (dice.roll(200) as i32, dice.roll(150) as i32);
        let (w, h) = (4 + dice.roll(52) as i32, 4 + dice.roll(38) as i32);
        let z = (1 + dice.roll(0x7ffe) as i32) * 0x200;
        let color = std::array::from_fn(|_| dice.roll(64) as i32);
        let corner = |dx: i32, dy: i32| Corner {
            x: x + dx,
            y: y + dy,
            fine: [(x + dx) * 16, (y + dy) * 16],
            z,
            w: 0x1000,
            color,
            // Off the edges of texels, where rounding decides.
            texture: [dx * 16 - 158, dy * 16 - 158],
        };
        Polygon {
            attr,
            texture,
            palette: dice.roll(64),
            corners: vec![corner(0, 0), corner(0, h), corner(w, h), corner(w, 0)],
        }
    }

    /// The graphics chip. A computer without one passes the tests over, unless
    /// it is told that it needs one.
    fn chip() -> Option<Fine> {
        let chip = Fine::new(2);
        if let Err(e) = &chip {
            assert!(std::env::var_os("EZDS_NEED_GL").is_none(), "{e}");
            eprintln!("skipped: {e}");
        }
        chip.ok()
    }

    /// The share of pixels, in thousandths, that the graphics chip draws
    /// otherwise than [`Raster`]. `None` when there is none.
    fn difference(control: u16, make: impl Fn(&mut Dice) -> Polygon) -> Option<usize> {
        compared(control, 1, make)
    }

    fn compared(control: u16, mode: u32, make: impl Fn(&mut Dice) -> Polygon) -> Option<usize> {
        let mut fine = chip()?;
        let mut dice = Dice(1);
        let mut io: Vec<u8> = (0..0x400).map(|_| dice.roll(256) as u8).collect();
        io[0x60..0x62].copy_from_slice(&control.to_le_bytes());
        io[0x340] = 3;
        io[0x350..0x360].copy_from_slice(&[
            0x33, 0xa2, 0x1f, 9, 0xff, 0x7f, 40, 200, 0x55, 0x23, 20, 0, 0, 0x20, 0, 0,
        ]);
        for (i, v) in io[0x360..0x380].iter_mut().enumerate() {
            *v = i as u8 * 4;
        }
        let mut raster = Raster::default();
        raster.images.fill_with(|| dice.roll(256) as u8);
        raster.palettes.fill_with(|| dice.roll(256) as u8);
        let polygons: Vec<_> = (0..150).map(|_| make(&mut dice)).collect();
        raster.draw(&io, &polygons, mode);
        let mut out = vec![Pixel::default(); WIDTH * HEIGHT];
        // Twice, as the second finds what the first left.
        for _ in 0..2 {
            fine.draw(&Work {
                io: &io,
                images: &raster.images,
                palettes: &raster.palettes,
                polygons: &polygons,
                mode,
            });
        }
        fine.reduce(&mut out);
        let near = |a: &Pixel, b: &Pixel| {
            let color = a.color.iter().zip(b.color).all(|(a, b)| a.abs_diff(b) <= 3);
            // What is transparent has no color.
            (color || a.alpha == 0) && a.alpha.abs_diff(b.alpha) <= 1
        };
        let drawn = raster.pixels.iter().zip(&out);
        let other = drawn.filter(|(a, b)| !near(a, b)).count();
        Some(other * 1000 / out.len())
    }

    /// Attributes: alpha, polygon number, how it is drawn.
    fn attr(dice: &mut Dice, solid: bool, how: u32) -> u32 {
        let alpha = if solid { 31 } else { 1 + dice.roll(31) };
        let bits = dice.roll(4) << 11 & 1 << 11 | dice.roll(2) << 15;
        alpha << 16 | (1 + dice.roll(62)) << 24 | how << 4 | bits
    }

    /// A faint white over black, as over the title of Super Mario 64 DS.
    #[test]
    fn blending_drops_fractions_as_the_console_does() {
        let Some(mut fine) = chip() else {
            return;
        };
        let mut io = vec![0; 0x400];
        io[0x60] = 8;
        io[0x352..0x356].copy_from_slice(&[31, 0, 0xff, 0x7f]);
        let polygons: Vec<_> = (1..=6)
            .map(|n| {
                let mut p = rectangle(&mut Dice(1), n << 24 | n << 16, 0);
                for c in &mut p.corners {
                    c.color = [63, 40, 9];
                }
                p
            })
            .collect();
        let mut raster = Raster::default();
        // The title's own, then others: eight bits cannot tell each one apart.
        for (polygons, most) in [
            (&polygons[..1], 0),
            (&polygons[2..3], 1),
            (&polygons[..], 1),
        ] {
            raster.draw(&io, polygons, 1);
            fine.draw(&Work {
                io: &io,
                images: &raster.images,
                palettes: &raster.palettes,
                polygons,
                mode: 1,
            });
            let mut out = vec![Pixel::default(); WIDTH * HEIGHT];
            fine.reduce(&mut out);
            assert!(raster.pixels.iter().any(|p| p.color != [0; 3]));
            for (a, b) in raster.pixels.iter().zip(&out) {
                let far = std::array::from_fn::<_, 3, _>(|i| a.color[i].abs_diff(b.color[i]));
                assert!(far.iter().all(|&d| d <= most), "{a:?} {b:?}");
            }
        }
    }

    /// Sorted by w: a range that the chip can work out, and one that it cannot.
    #[test]
    fn the_order_by_w_is_the_same() {
        for (nearest, steps) in [(0x4000, 900), (0x40, 0x3_0000)] {
            let make = |solid: bool| {
                move |d: &mut Dice| {
                    let attr = attr(d, solid, 0);
                    let mut p = rectangle(d, attr, 0);
                    let w = nearest * (1 + d.roll(steps) as i32);
                    p.corners.iter_mut().for_each(|c| c.w = w);
                    p
                }
            };
            for (name, control, solid) in [
                ("solid", 8, true),
                ("blending", 8, false),
                ("fog", 8 | 128, true),
                ("outlines", 8 | 32, true),
                ("rear picture", 8 | 128 | 0x4000, true),
            ] {
                let other = compared(control, 3, make(solid));
                eprintln!("{nearest:#x}, {name}: {other:?}");
                assert!(other.is_none_or(|n| n <= 10), "{name}: {other:?} of 1000");
            }
        }
    }

    /// A floor into the distance, and one a little further that asks for equal
    /// depth. What is behind the background is not seen.
    #[test]
    fn a_surface_at_equal_depth_is_drawn_over_the_other() {
        let Some(mut fine) = chip() else {
            return;
        };
        let mut raster = Raster::default();
        let mut io = vec![0; 0x400];
        for (mode, far, behind) in [
            (1, 0x40_0000, 0x7fff),
            (3, 0x40_0000, 0x7fff),
            (3, 0x7f_0000, 0x7fff),
            (3, 0x7f_0000, 0x400_u16),
        ] {
            io[0x354..0x356].copy_from_slice(&behind.to_le_bytes());
            let floor = |attr: u32, further: i32, color: [i32; 3]| {
                let corner = |x: i32, y: i32, w: i32| Corner {
                    x,
                    y,
                    fine: [x * 16, y * 16],
                    z: 0x80_0000 - 0x1000_0000 / (w >> 8) + further,
                    w: w + further,
                    color,
                    texture: [0; 2],
                };
                Polygon {
                    attr: 31 << 16 | attr,
                    texture: 0,
                    palette: 0,
                    corners: vec![
                        corner(0, 0, far),
                        corner(0, 192, 0x4000),
                        corner(256, 192, 0x4000),
                        corner(256, 0, far),
                    ],
                }
            };
            let polygons = [floor(0, 0, [63, 0, 0]), floor(1 << 14, 0x80, [0, 63, 0])];
            raster.draw(&io, &polygons, mode);
            fine.draw(&Work {
                io: &io,
                images: &raster.images,
                palettes: &raster.palettes,
                polygons: &polygons,
                mode,
            });
            let mut out = vec![Pixel::default(); WIDTH * HEIGHT];
            fine.reduce(&mut out);
            let drawn = raster.pixels.iter().zip(&out);
            let other = drawn.filter(|(a, b)| a.color != b.color).count();
            // Up to two lines, where it is steep and where it is cut off.
            assert!(other <= 2 * WIDTH, "{mode} {far:#x} {behind:#x}: {other}");
        }
    }

    #[test]
    fn the_graphics_chip_draws_what_the_software_does() {
        let texture = |dice: &mut Dice, format: u32| {
            dice.roll(0x10000)
                | dice.roll(16) << 16
                | dice.roll(5) << 20
                | dice.roll(5) << 23
                | format << 26
                | dice.roll(2) << 29
        };
        let mut found = vec![];
        for format in 0..8 {
            let name = format!("texture format {format}");
            found.push((
                name,
                difference(1 | 4 | 8, |d| {
                    let how = d.roll(2);
                    let attr = attr(d, true, how);
                    let texture = texture(d, format);
                    rectangle(d, attr, texture)
                }),
            ));
        }
        let plain = |solid: bool, how: Option<u32>| {
            move |d: &mut Dice| {
                let how = how.unwrap_or_else(|| [0, 2, 3][d.roll(3) as usize]);
                let mut attr = attr(d, solid, how);
                // Some shadows are masks.
                if how == 3 && d.roll(2) == 0 {
                    attr &= !(63 << 24);
                }
                rectangle(d, attr, 0)
            }
        };
        for (name, control, solid, how) in [
            ("blending", 8, false, Some(0)),
            ("no blending", 0, false, Some(0)),
            ("toon", 8, true, Some(2)),
            ("highlight", 2 | 8, true, Some(2)),
            ("shadows", 8, false, None),
            ("outlines", 8 | 32, true, Some(0)),
            ("fog", 8 | 128, false, Some(0)),
            ("fog on alpha only", 8 | 128 | 64, false, Some(0)),
            ("dense fog", 8 | 128 | 5 << 8, true, Some(0)),
            ("rear picture", 8 | 128 | 0x4000, true, Some(0)),
        ] {
            found.push((name.into(), difference(control, plain(solid, how))));
        }
        eprintln!("{found:?}");
        // Starting it compares a picture, too.
        if Fine::new(2).is_ok() {
            assert!(Fine::new(4).is_ok());
        }
        for (name, other) in found {
            assert!(other.is_none_or(|n| n <= 10), "{name}: {other:?} of 1000");
        }
    }
}
