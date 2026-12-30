//! Drawing the screen: the game picture and the touch controls on top of
//! the shared UI framebuffer.

use ezds::console::Button;
use ezds::fb::{Framebuffer, Rgb};
use ezds::ui::draw::{self, color};
use ezds::video::{Filter, Scaler};
use std::sync::Arc;

use crate::layout::{Circle, Layout, Pill, Screen};

/// Mix `rgb` over `px` with `alpha` (0-255).
#[inline]
fn blend(px: &mut Rgb, rgb: Rgb, alpha: u32) {
    // Red and blue share a word; dividing by 255 is two shifts.
    let mix = |s: u32, d: u32| {
        let v = s * alpha + d * (255 - alpha) + 0x80_0080;
        ((v + (v >> 8 & 0xff_00ff)) >> 8) & 0xff_00ff
    };
    *px = mix(rgb & 0xff_00ff, *px & 0xff_00ff) | mix(rgb >> 8 & 0xff, *px >> 8 & 0xff) << 8;
}

/// A filled, softly edged disc.
pub fn disc(fb: &mut Framebuffer, c: Circle, rgb: Rgb, alpha: u32) {
    capsule(fb, c.x, c.x, c.y, c.r, rgb, alpha);
}

/// Every point within `r` of the line from (`ax`, `y`) to (`bx`, `y`), in
/// one pass so no pixel is blended twice.
fn capsule(fb: &mut Framebuffer, ax: f32, bx: f32, cy: f32, r: f32, rgb: Rgb, alpha: u32) {
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let (x0, x1) = (
        ((ax - r).floor() as i32).max(0),
        ((bx + r).ceil() as i32).min(w - 1),
    );
    let (y0, y1) = (
        ((cy - r).floor() as i32).max(0),
        ((cy + r).ceil() as i32).min(h - 1),
    );
    let px = fb.pixels_mut();
    for y in y0..=y1 {
        let row = &mut px[(y * w) as usize..][..w as usize];
        let fy = y as f32 + 0.5 - cy;
        // Solid between these; only the ends need their distance.
        let half = ((r - 1.0).max(0.0).powi(2) - fy * fy).max(0.0).sqrt();
        let (mut s0, mut s1) = ((ax - half).ceil() as i32, (bx + half).floor() as i32 - 1);
        if half == 0.0 || s0 > s1 {
            (s0, s1) = (x1 + 1, x1);
        }
        let (s0, s1) = (s0.clamp(x0, x1 + 1), s1.clamp(x0 - 1, x1));
        for x in (x0..s0).chain(s1 + 1..=x1) {
            let fx = x as f32 + 0.5;
            let d = ((fx - fx.clamp(ax, bx)).hypot(fy) - r).clamp(-1.0, 0.0);
            // d is -1 inside, 0 at the edge: one pixel of anti-aliasing.
            let a = (alpha as f32 * -d) as u32;
            if a > 0 {
                blend(&mut row[x as usize], rgb, a);
            }
        }
        if s0 <= s1 {
            for p in &mut row[s0 as usize..=s1 as usize] {
                blend(p, rgb, alpha);
            }
        }
    }
}

/// Under white signs: dark enough for a bright picture, light enough for the
/// background.
const BASE: (Rgb, u32) = (0x3a_40_50, 170);

/// A rounded rectangle with a centred label.
fn pill(fb: &mut Framebuffer, p: Pill, label: &str, lit: bool) {
    let r = p.h as f32 / 2.0;
    // Lit: the accent blue, solid enough for the white label to read.
    let (fill, alpha) = if lit { (0x3a_7b_d5, 220) } else { BASE };
    capsule(
        fb,
        p.x as f32 + r,
        (p.x + p.w as i32) as f32 - r,
        p.y as f32 + r,
        r,
        fill,
        alpha,
    );
    // As large as fits inside.
    let scale = (p.w * 9 / 10 / draw::text_width(label, 1).max(1))
        .min(p.h / 14)
        .max(1);
    let tw = draw::text_width(label, scale) as i32;
    let th = draw::line_height(scale) as i32;
    draw::text(
        fb,
        p.x + (p.w as i32 - tw) / 2,
        p.y + (p.h as i32 - th) / 2 + scale as i32,
        label,
        0xf4_f6_fa,
        scale,
    );
}

/// A translucent rectangle (no anti-aliasing needed on straight edges).
fn band(fb: &mut Framebuffer, x: i32, y: i32, w: usize, h: usize, rgb: Rgb, alpha: u32) {
    let fw = fb.width() as i32;
    let fh = fb.height() as i32;
    let (x0, x1) = (x.clamp(0, fw), (x + w as i32).clamp(0, fw));
    let px = fb.pixels_mut();
    for yy in y.max(0)..(y + h as i32).min(fh) {
        let row = &mut px[(yy * fw) as usize..][..fw as usize];
        for p in &mut row[x0 as usize..x1.max(x0) as usize] {
            blend(p, rgb, alpha);
        }
    }
}

/// The D-pad: a disc with a cross, the pressed arms lit.
fn dpad(fb: &mut Framebuffer, c: Circle, pressed: u16) {
    disc(fb, c, BASE.0, BASE.1);
    let arm = c.r * 0.34;
    let reach = c.r * 0.86;
    let base = 0xd8_dc_e6;
    let alpha = 110;
    // Horizontal and vertical bars of the cross.
    band(
        fb,
        (c.x - reach) as i32,
        (c.y - arm) as i32,
        (2.0 * reach) as usize,
        (2.0 * arm) as usize,
        base,
        alpha,
    );
    band(
        fb,
        (c.x - arm) as i32,
        (c.y - reach) as i32,
        (2.0 * arm) as usize,
        (reach - arm) as usize,
        base,
        alpha,
    );
    band(
        fb,
        (c.x - arm) as i32,
        (c.y + arm) as i32,
        (2.0 * arm) as usize,
        (reach - arm) as usize,
        base,
        alpha,
    );
    let lit = 0xff_ff_ff;
    let arms = [
        (Button::UP, (c.x - arm, c.y - reach, 2.0 * arm, reach - arm)),
        (Button::DOWN, (c.x - arm, c.y + arm, 2.0 * arm, reach - arm)),
        (
            Button::LEFT,
            (c.x - reach, c.y - arm, reach - arm, 2.0 * arm),
        ),
        (
            Button::RIGHT,
            (c.x + arm, c.y - arm, reach - arm, 2.0 * arm),
        ),
    ];
    for (bit, (x, y, w, h)) in arms {
        if pressed & bit != 0 {
            band(fb, x as i32, y as i32, w as usize, h as usize, lit, 200);
        }
    }
}

/// A round face button with its letter.
fn face(fb: &mut Framebuffer, c: Circle, label: &str, rgb: Rgb, lit: bool) {
    disc(fb, c, rgb, if lit { 235 } else { 150 });
    let scale = ((c.r / 12.0) as usize).max(1);
    let tw = draw::text_width(label, scale) as i32;
    let th = (7 * scale) as i32;
    draw::text(
        fb,
        c.x as i32 - tw / 2 + scale as i32 / 2,
        c.y as i32 - th / 2,
        label,
        0xff_ff_ff,
        scale,
    );
}

/// The touch controls; `speed` is the fast-forward speed (1 = normal).
pub fn controls(fb: &mut Framebuffer, l: &Layout, pressed: u16, speed: u32) {
    dpad(fb, l.dpad, pressed);
    // The console's own button colours.
    face(fb, l.a, "A", 0xe0_4a_3a, pressed & Button::A != 0);
    face(fb, l.b, "B", 0xd8_a0_20, pressed & Button::B != 0);
    face(fb, l.x, "X", 0x3a_6b_d5, pressed & Button::X != 0);
    face(fb, l.y, "Y", 0x2f_96_4c, pressed & Button::Y != 0);
    pill(fb, l.l, "L", pressed & Button::L != 0);
    pill(fb, l.r, "R", pressed & Button::R != 0);
    pill(fb, l.select, "SELECT", pressed & Button::SELECT != 0);
    pill(fb, l.start, "START", pressed & Button::START != 0);
    pill(fb, l.menu, "MENU", false);
    if let Some(view) = l.view {
        pill(fb, view, "VIEW", false);
    }
    let fast = if speed > 1 {
        format!(">> x{speed}")
    } else {
        ">>".to_string()
    };
    pill(fb, l.fast, &fast, speed > 1);
}

/// Draw a DS screen at `at`, from a picture `k` times 256 x 192 pixels large.
pub fn screen(fb: &mut Framebuffer, at: Screen, src: &[Rgb], k: usize) {
    let fw = fb.width();
    let columns: Vec<usize> = (0..at.w).map(|x| x * 256 * k / at.w).collect();
    let px = fb.pixels_mut();
    let mut drawn = None;
    for y in 0..at.h {
        let to = (at.y + y) * fw + at.x;
        let line = y * 192 * k / at.h;
        if drawn == Some(line) {
            // The same line again.
            px.copy_within(to - fw..to - fw + at.w, to);
            continue;
        }
        drawn = Some(line);
        let row = &src[line * 256 * k..][..256 * k];
        for (dst, &x) in px[to..to + at.w].iter_mut().zip(&columns) {
            *dst = row[x];
        }
    }
}

/// Everything a picture of a running game is drawn from.
pub struct Scene {
    pub layout: Layout,
    /// The top screen's pixels, then the touch screen's, and how many times
    /// finer than the console's they are.
    pub pixels: Arc<Vec<Rgb>>,
    pub finer: usize,
    pub filter: Filter,
    /// The buttons held; None hides the touch controls.
    pub pressed: Option<u16>,
    pub speed: u32,
    pub message: Option<String>,
    /// How much of the display's top the camera takes.
    pub top: usize,
}

impl Scene {
    /// `scalers` keep their buffers from picture to picture.
    pub fn draw(&self, fb: &mut Framebuffer, scalers: &mut [Scaler; 2]) {
        let (w, h) = self.layout.canvas;
        if (fb.width(), fb.height()) != (w, h) {
            *fb = Framebuffer::new(w, h);
        }
        fb.clear(color::BG);
        let (top, touch) = self.pixels.split_at(self.pixels.len() / 2);
        let screens = self.layout.screens.into_iter().zip([top, touch]);
        for ((at, pixels), scaler) in screens.zip(scalers) {
            if self.finer > 1 {
                // Shown as it is, or halved if it is much too fine.
                let k = self.finer;
                if at.w * 2 <= 256 * k {
                    screen(fb, at, scaler.shrink(pixels, 256 * k, 2), k / 2);
                } else {
                    screen(fb, at, pixels, k);
                }
                continue;
            }
            if self.filter == Filter::Nearest {
                screen(fb, at, pixels, 1);
                continue;
            }
            // Filters work in whole steps: the next one up, if it is not too
            // much for them.
            let k = at.w.div_ceil(256).min(self.filter.most());
            scaler.filter = self.filter;
            screen(fb, at, scaler.run(pixels, 256, 192, k), k);
        }
        if let Some(pressed) = self.pressed {
            controls(fb, &self.layout, pressed, self.speed);
        }
        if let Some(text) = &self.message {
            message(fb, &self.layout, self.top, text);
        }
    }
}

/// Text on the canvas is this many times the font's size.
pub fn text_scale(l: &Layout) -> usize {
    (l.unit * 2.0).round().max(1.0) as usize
}

/// The same for menus, whose lines a finger has to hit.
pub fn menu_scale(l: &Layout) -> usize {
    (l.unit * 3.0).round().max(1.0) as usize
}

/// A line that is shown for a few seconds.
pub fn message(fb: &mut Framebuffer, l: &Layout, top: usize, text: &str) {
    let scale = text_scale(l);
    let (cw, pad) = (l.canvas.0, 6 * scale);
    let text = draw::ellipsize(text, cw - 4 * pad, scale);
    let w = draw::text_width(&text, scale) + 2 * pad;
    let h = draw::line_height(scale) + pad;
    let (x, y) = ((cw.saturating_sub(w) / 2) as i32, (pad + top) as i32);
    draw::panel(fb, x, y, w, h, true);
    let y = y + (pad / 2) as i32;
    draw::text(fb, x + pad as i32, y, &text, color::TEXT, scale);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::View;

    #[test]
    fn a_disc_covers_its_centre_and_not_its_corners() {
        let mut fb = Framebuffer::new(40, 40);
        disc(
            &mut fb,
            Circle {
                x: 20.0,
                y: 20.0,
                r: 10.0,
            },
            0xff_ff_ff,
            255,
        );
        assert_eq!(fb.pixel(20, 20), 0xff_ff_ff);
        assert_eq!(fb.pixel(11, 11), 0);
        assert_eq!(fb.pixel(0, 0), 0);
    }

    #[test]
    fn a_capsule_is_even_inside_and_soft_at_the_edge() {
        for r in [0.4, 1.0, 7.3, 15.0] {
            let mut fb = Framebuffer::new(60, 40);
            let (ax, bx, cy) = (18.2, 40.7, 20.5);
            capsule(&mut fb, ax, bx, cy, r, 0xff_ff_ff, 200);
            for y in 0..40 {
                for x in 0..60 {
                    let fx = x as f32 + 0.5;
                    let d = (fx - fx.clamp(ax, bx)).hypot(y as f32 + 0.5 - cy);
                    let want = (200.0 * (r - d).clamp(0.0, 1.0)) as i32;
                    let got = (fb.pixel(x, y) & 0xff) as i32;
                    assert!((want - got).abs() <= 1, "{r} {x} {y}: {got}, not {want}");
                }
            }
        }
    }

    #[test]
    fn blending_mixes_by_alpha() {
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_80_00, 255);
        assert_eq!(p, 0xff_80_00);
        let mut p = 0x00_00_00;
        blend(&mut p, 0xff_ff_ff, 128);
        assert_eq!(p, 0x80_80_80);
    }

    #[test]
    fn controls_and_screens_draw_in_every_view() {
        for (w, h) in [(2400, 1080), (1080, 2400), (1280, 800)] {
            for view in View::ALL {
                let l = Layout::new(w, h, 0, view);
                let mut fb = Framebuffer::new(w, h);
                for (i, s) in l.screens.into_iter().enumerate() {
                    screen(&mut fb, s, &[0x12_34_56 + i as u32; 256 * 192], 1);
                }
                for (i, s) in l.screens.into_iter().enumerate() {
                    for (x, y) in [(s.x, s.y), (s.x + s.w - 1, s.y + s.h - 1)] {
                        assert_eq!(fb.pixel(x, y), 0x12_34_56 + i as u32);
                    }
                }
                controls(&mut fb, &l, 0xfff, 8);
                assert_ne!(fb.pixel(l.a.x as usize, l.a.y as usize), 0x12_34_56);
            }
        }
    }
}
