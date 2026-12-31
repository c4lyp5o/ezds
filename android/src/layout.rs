//! Where everything goes on the screen, and what a touch presses. Plain
//! geometry, so it is tested on the desktop.

use ezds::console::Button;

/// The canvas is the screen itself, or the screen divided by a whole number
/// when its short side is longer than this.
const CANVAS_SHORT_SIDE: usize = 1080;

/// The canvas size for a `screen_w` x `screen_h` window.
pub fn canvas_size(screen_w: usize, screen_h: usize) -> (usize, usize) {
    let k = screen_w.min(screen_h).div_ceil(CANVAS_SHORT_SIDE).max(1);
    ((screen_w / k).max(320), (screen_h / k).max(320))
}

/// How the two screens share a wide display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// The top screen at full height, the touch screen beside it.
    #[default]
    BigTop,
    /// The touch screen at full height, the top screen beside it.
    BigTouch,
    /// Both as large as fits, side by side.
    Sides,
    /// One above the other at full height.
    Stacked,
}

impl View {
    pub const ALL: [View; 4] = [View::BigTop, View::BigTouch, View::Sides, View::Stacked];

    /// The name in the settings file.
    pub fn name(self) -> &'static str {
        ["big-top", "big-touch", "sides", "stacked"][self as usize]
    }

    pub fn label(self) -> &'static str {
        ["big top", "big touch", "side by side", "stacked"][self as usize]
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.name() == name)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }
}

/// Where one of the DS's screens is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Screen {
    /// The largest at (x, y) within `w` x `h`.
    fn within(x: usize, y: usize, w: usize, h: usize) -> Self {
        let w = w.min(h * 4 / 3);
        Screen {
            x,
            y,
            w,
            h: w * 3 / 4,
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (x, y) = (x - self.x as f32, y - self.y as f32);
        (0.0..self.w as f32).contains(&x) && (0.0..self.h as f32).contains(&y)
    }

    /// The DS pixel at (x, y), or the nearest one.
    pub fn pixel(&self, x: f32, y: f32) -> (u8, u8) {
        let x = (x - self.x as f32) * 256.0 / self.w as f32;
        let y = (y - self.y as f32) * 192.0 / self.h as f32;
        (x.clamp(0.0, 255.0) as u8, y.clamp(0.0, 191.0) as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

impl Circle {
    /// Whether (x, y) is within `reach` radii of the centre.
    fn reaches(&self, x: f32, y: f32, reach: f32) -> bool {
        let (dx, dy) = (x - self.x, y - self.y);
        dx * dx + dy * dy <= (self.r * reach) * (self.r * reach)
    }
}

/// A rounded button: L, R, Select, Start, the menu button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pill {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
}

impl Pill {
    /// Hit test with `slack` extra pixels all round (fingers are blunt).
    fn hit(&self, x: f32, y: f32, slack: f32) -> bool {
        x >= self.x as f32 - slack
            && x < (self.x + self.w as i32) as f32 + slack
            && y >= self.y as f32 - slack
            && y < (self.y + self.h as i32) as f32 + slack
    }
}

/// The screen's arrangement for one canvas size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub canvas: (usize, usize),
    /// Canvas pixels to a unit; the short side is 540 units.
    pub unit: f32,
    /// The top screen and the touch screen.
    pub screens: [Screen; 2],
    pub dpad: Circle,
    pub a: Circle,
    pub b: Circle,
    pub x: Circle,
    pub y: Circle,
    /// The shoulder buttons.
    pub l: Pill,
    pub r: Pill,
    pub select: Pill,
    pub start: Pill,
    pub menu: Pill,
    /// The speed button: normal, x2, x4, x8.
    pub fast: Pill,
    /// Changes the [`View`]; only on a wide display.
    pub view: Option<Pill>,
    /// Blows into the microphone; only in a game that `listens`.
    pub blow: Pill,
    pub listens: bool,
}

impl Layout {
    /// `top` is how much of a tall display's top the camera takes.
    pub fn new(cw: usize, ch: usize, top: usize, view: View) -> Self {
        let wide = cw > ch;
        let unit = cw.min(ch) as f32 / 540.0;
        let (w, h) = (cw as f32 / unit, ch as f32 / unit);
        let screens = Self::screens(cw, ch, top, view);

        // Everything from here on is in units.
        let (margin, gap) = (14.0, 8.0);
        let (mut dpad_r, mut button_r) = (88.0f32, 34.0f32);
        let pill_h = 34.0;
        let pill = |x: f32, y: f32, w: f32| Pill {
            x: (x * unit) as i32,
            y: (y * unit) as i32,
            w: (w * unit) as usize,
            h: (pill_h * unit) as usize,
        };
        let row = |x: f32, y: f32, w: f32, n: usize, i: usize| {
            let each = (w - gap * (n - 1) as f32) / n as f32;
            let wide = each.min(96.0);
            // Spread over the row, in the middle of their shares.
            pill(x + (each + gap) * i as f32 + (each - wide) / 2.0, y, wide)
        };

        let cy;
        let (l, r, select, start, menu, fast, view_pill);
        // Under L, where it covers the least.
        let mut blow = pill(margin, margin + pill_h + gap, 96.0);
        if wide {
            // The four round buttons are 5 radii across.
            let bottom = h - margin;
            cy = bottom - dpad_r;
            let buttons = button_r * 5.0;
            let right = w - margin - 96.0;
            l = pill(margin, margin, 96.0);
            match view {
                View::BigTop | View::BigTouch => {
                    // Under the small screen, two rows of three; beside the
                    // round buttons if there is no room above them.
                    let small = screens[usize::from(view == View::BigTop)];
                    let x = small.x as f32 / unit + gap;
                    let y = (small.y + small.h) as f32 / unit + gap;
                    let rows = 2.0 * (pill_h + gap);
                    let mut across = w - x - margin;
                    if y + rows + button_r * 0.5 > cy - button_r * 2.5 {
                        across -= buttons + gap;
                    }
                    let at =
                        |i: usize| row(x, y + (i / 3) as f32 * (pill_h + gap), across, 3, i % 3);
                    (fast, view_pill, r) = (at(0), at(1), at(2));
                    (select, start, menu) = (at(3), at(4), at(5));
                }
                View::Sides => {
                    let x = margin + dpad_r * 2.0 + gap * 2.0;
                    let across = w - margin - buttons - gap * 2.0 - x;
                    let at = |i| row(x, bottom - pill_h, across, 5, i);
                    r = pill(right, margin, 96.0);
                    (select, start) = (at(0), at(1));
                    (fast, view_pill, menu) = (at(2), at(3), at(4));
                }
                View::Stacked => {
                    // In the columns left and right of the screens.
                    let side = screens[0].x as f32 / unit;
                    let across = side - margin - gap;
                    let y = margin + pill_h + gap * 2.0;
                    r = pill(right, margin, 96.0);
                    dpad_r = dpad_r.min(across / 2.0);
                    button_r = button_r.min(across / 5.0);
                    fast = row(margin, y, across, 2, 0);
                    select = row(margin, y, across, 2, 1);
                    let x = w - side + gap;
                    start = row(x, y, across, 3, 0);
                    view_pill = row(x, y, across, 3, 1);
                    menu = row(x, y, across, 3, 2);
                    blow = row(margin, y + pill_h + gap, across, 1, 0);
                }
            }
        } else {
            // Below the screens, or over them where there is too little room.
            let needed = pill_h * 2.0 + gap * 2.0 + margin + dpad_r * 2.0;
            let under = (screens[1].y + screens[1].h) as f32 / unit + gap;
            let y = under.min(h - needed);
            let at = |i| row(margin, y, w - margin * 2.0, 4, i);
            (l, fast, menu, r) = (at(0), at(1), at(2), at(3));
            // The rest goes in the middle of what is left.
            let free = h - margin - (y + pill_h);
            cy = y + pill_h + free / 2.0;
            let x = margin + dpad_r * 2.0 + gap;
            let across = w - margin - button_r * 5.0 - gap - x;
            let low = cy + dpad_r - pill_h * 0.5;
            select = row(x, low, across, 2, 0);
            start = row(x, low, across, 2, 1);
            view_pill = select;
            blow = row(x, low - pill_h - gap, across, 1, 0);
        }

        // The D-pad on the left; on the right A, B, X and Y in a diamond, as
        // on the console's pad, their centres 1.5 radii from its middle.
        let circle = |x: f32, y: f32, r: f32| Circle {
            x: x * unit,
            y: y * unit,
            r: r * unit,
        };
        let spread = button_r * 1.5;
        let mid = w - margin - button_r * 2.5;
        let at = |dx: f32, dy: f32| circle(mid + dx * spread, cy + dy * spread, button_r);
        Layout {
            canvas: (cw, ch),
            unit,
            screens,
            dpad: circle(margin + dpad_r, cy, dpad_r),
            a: at(1.0, 0.0),
            b: at(0.0, 1.0),
            x: at(0.0, -1.0),
            y: at(-1.0, 0.0),
            l,
            r,
            select,
            start,
            menu,
            fast,
            view: wide.then_some(view_pill),
            blow,
            listens: false,
        }
    }

    /// The screens, as large as fits.
    fn screens(cw: usize, ch: usize, top: usize, view: View) -> [Screen; 2] {
        if cw <= ch {
            // One above the other, over the full width.
            let first = Screen::within(0, top, cw, (ch - top) / 2);
            let x = (cw - first.w) / 2;
            let first = Screen { x, ..first };
            return [
                first,
                Screen {
                    y: top + first.h,
                    ..first
                },
            ];
        }
        match view {
            View::BigTop | View::BigTouch => {
                // On a squarer display the small one keeps a quarter.
                let big = Screen::within(0, 0, cw * 3 / 4, ch);
                let small = Screen::within(big.w, 0, cw - big.w, ch);
                if view == View::BigTop {
                    [big, small]
                } else {
                    [small, big]
                }
            }
            View::Sides => {
                let left = Screen::within(0, 0, cw / 2, ch);
                let x = cw / 2 - left.w;
                [Screen { x, ..left }, Screen { x: cw / 2, ..left }]
            }
            View::Stacked => {
                let first = Screen::within(0, 0, cw, ch / 2);
                let x = (cw - first.w) / 2;
                [
                    Screen { x, ..first },
                    Screen {
                        x,
                        y: first.h,
                        ..first
                    },
                ]
            }
        }
    }

    /// Whether (x, y) is on a button as drawn, without the extra reach.
    pub fn on_button(&self, x: f32, y: f32) -> bool {
        [self.dpad, self.a, self.b, self.x, self.y]
            .iter()
            .any(|c| c.reaches(x, y, 1.0))
            || [self.l, self.r, self.select, self.start]
                .iter()
                .any(|p| p.hit(x, y, 0.0))
            || self.listens && self.blow.hit(x, y, 0.0)
    }

    /// The DS buttons a finger at (x, y) presses.
    pub fn buttons_at(&self, x: f32, y: f32) -> u16 {
        let mut pressed = 0;
        if self.dpad.reaches(x, y, 1.35) {
            let (dx, dy) = (x - self.dpad.x, y - self.dpad.y);
            // A small dead centre; otherwise eight directions, a diagonal
            // when the finger is well off both axes.
            if dx.hypot(dy) > self.dpad.r * 0.18 {
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax > ay * 0.45 {
                    pressed |= if dx > 0.0 {
                        Button::RIGHT
                    } else {
                        Button::LEFT
                    };
                }
                if ay > ax * 0.45 {
                    pressed |= if dy > 0.0 { Button::DOWN } else { Button::UP };
                }
            }
        }
        // Neighbours reach far enough that a finger between them presses both.
        for (c, bit) in [
            (self.a, Button::A),
            (self.b, Button::B),
            (self.x, Button::X),
            (self.y, Button::Y),
        ] {
            if c.reaches(x, y, 1.3) {
                pressed |= bit;
            }
        }
        for (p, bit) in [
            (self.select, Button::SELECT),
            (self.start, Button::START),
            (self.l, Button::L),
            (self.r, Button::R),
        ] {
            if p.hit(x, y, self.slack()) {
                pressed |= bit;
            }
        }
        if self.listens && self.blow.hit(x, y, self.slack()) {
            pressed |= Button::BLOW;
        }
        pressed
    }

    /// Whether (x, y) is on the menu button.
    pub fn on_menu(&self, x: f32, y: f32) -> bool {
        self.menu.hit(x, y, self.slack())
    }

    pub fn on_fast(&self, x: f32, y: f32) -> bool {
        self.fast.hit(x, y, self.slack())
    }

    pub fn on_view(&self, x: f32, y: f32) -> bool {
        self.view.is_some_and(|p| p.hit(x, y, self.slack()))
    }

    /// Extra reach of the pills: less than half the gap between them.
    fn slack(&self) -> f32 {
        self.unit * 3.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: [(usize, usize); 7] = [
        (1080, 2400),
        (1080, 1920),
        (1440, 3120),
        (720, 1600),
        (1200, 1920),
        (1536, 2048),
        (400, 700),
    ];

    /// Every window, both ways up, in every view.
    fn layouts() -> impl Iterator<Item = (String, Layout)> {
        WINDOWS
            .into_iter()
            .flat_map(|(w, h)| [(w, h), (h, w)])
            .flat_map(|(w, h)| View::ALL.map(|v| (w, h, v)))
            .map(|(w, h, v)| {
                let (cw, ch) = canvas_size(w, h);
                (format!("{w}x{h} {v:?}"), Layout::new(cw, ch, ch / 30, v))
            })
    }

    #[test]
    fn the_screens_fill_the_phone() {
        let at = |x, y, w, h| Screen { x, y, w, h };
        let new = |w, h, view| Layout::new(w, h, 0, view).screens;
        let (big, small) = (at(0, 0, 1440, 1080), at(1440, 0, 960, 720));
        assert_eq!(new(2400, 1080, View::BigTop), [big, small]);
        assert_eq!(new(2400, 1080, View::BigTouch), [small, big]);
        assert_eq!(
            new(2400, 1080, View::Sides),
            [at(0, 0, 1200, 900), at(1200, 0, 1200, 900)]
        );
        assert_eq!(
            new(2400, 1080, View::Stacked),
            [at(840, 0, 720, 540), at(840, 540, 720, 540)]
        );
        assert_eq!(
            new(1080, 2400, View::Sides),
            [at(0, 0, 1080, 810), at(0, 810, 1080, 810)]
        );
    }

    #[test]
    fn everything_is_on_the_canvas_and_nothing_overlaps() {
        for (name, l) in layouts() {
            let (cw, ch) = (l.canvas.0 as f32, l.canvas.1 as f32);
            for s in l.screens {
                assert!(s.x + s.w <= l.canvas.0 && s.y + s.h <= l.canvas.1, "{name}");
            }
            // As boxes: left, top, right, bottom.
            let round = |c: Circle| (c.x - c.r, c.y - c.r, c.x + c.r, c.y + c.r);
            let pill = |p: Pill| {
                let (x, y) = (p.x as f32, p.y as f32);
                (x, y, x + p.w as f32, y + p.h as f32)
            };
            let pills = [l.l, l.r, l.select, l.start, l.menu, l.fast, l.blow];
            let mut boxes: Vec<_> = pills.into_iter().chain(l.view).map(pill).collect();
            boxes.push(round(l.dpad));
            let (left, right) = (round(l.y), round(l.a));
            boxes.push((left.0, round(l.x).1, right.2, round(l.b).3));
            for (i, a) in boxes.iter().enumerate() {
                assert!(
                    a.0 >= 0.0 && a.1 >= 0.0 && a.2 <= cw && a.3 <= ch,
                    "{name}: {i} at {a:?}"
                );
                assert!(a.2 - a.0 >= 30.0 * l.unit, "{name}: {i} is tiny");
                for (j, b) in boxes.iter().enumerate().skip(i + 1) {
                    let apart = a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1;
                    assert!(apart, "{name}: {i} at {a:?} and {j} at {b:?}");
                }
            }
        }
    }

    #[test]
    fn blow_is_a_button_only_in_a_game_that_listens() {
        for (name, mut l) in layouts() {
            let p = l.blow;
            let (x, y) = (p.x as f32 + p.w as f32 / 2.0, p.y as f32 + p.h as f32 / 2.0);
            assert_eq!(l.buttons_at(x, y) & Button::BLOW, 0, "{name}");
            l.listens = true;
            assert_eq!(l.buttons_at(x, y) & Button::BLOW, Button::BLOW, "{name}");
            assert!(l.on_button(x, y));
        }
    }

    #[test]
    fn a_tall_phone_keeps_its_buttons_off_the_screens() {
        let l = Layout::new(1080, 2400, 120, View::default());
        let end = (l.screens[1].y + l.screens[1].h) as f32;
        assert!(l.l.y as f32 > end && l.dpad.y - l.dpad.r > end);
        assert!(l.view.is_none());
    }
}
