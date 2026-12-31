//! The app as a state machine: touches, keys and picker results in; a
//! picture, sound and requests to the platform out. Nothing here touches
//! Android, so it runs (and is tested) anywhere.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ezds::accel;
use ezds::cheat::{Cheats, Choice};
use ezds::console::{Button, Console, LID_FRAMES};
use ezds::fb::Framebuffer;
use ezds::pace::{DS_FPS, Pacer, Refresh, local_time, next_speed, speed_label};
use ezds::ui::config::write_file;
use ezds::ui::draw::{self, color};
use ezds::ui::widgets::{Event, Menu, UiKey};
use ezds::video::Scaler;

use crate::layout::{Layout, canvas_size};
use crate::overlay::{self, Scene};
use crate::store::{Settings, Store};

/// A finger on the screen, in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down { id: i32, x: f32, y: f32 },
    Move { id: i32, x: f32, y: f32 },
    Up { id: i32, x: f32, y: f32 },
    Cancel,
}

/// A finger that went down in a game.
struct Finger {
    at: (f32, f32),
    /// It went down on the touch screen, and is the stylus until it lifts.
    pen: bool,
    /// Frames that saw it, and whether it has lifted.
    frames: u64,
    up: bool,
}

/// Even the shortest tap lasts this many frames, or a game may miss it.
const TAP: u64 = 3;

/// At most this many frames for one picture, times the speed. More would make
/// a game that is too slow for the phone jump as well.
const LATE: u64 = 2;

/// Frames that were missed are made up for over the next pictures, or their
/// sound would be missing. After this many pictures in a row the phone is too
/// slow for the game, and they are given up.
const CATCH_UP: u32 = 16;

/// A gamepad or keyboard button, by position (Android's own names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// The bottom face button (Android's BUTTON_A, Xbox A).
    South,
    East,
    West,
    North,
    Start,
    Select,
    /// The shoulder buttons.
    L,
    R,
    /// A trigger: steps the speed (normal, x2, x4, x8).
    Speed,
    /// The system back button, Escape, or a pad's Back/Mode button.
    Back,
}

/// What the file picker came back with.
#[derive(Clone, Debug, PartialEq)]
pub enum Picked {
    File(PathBuf),
    Cancelled,
    Failed(String),
}

/// Something only the platform can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    OpenPicker,
    /// Ask where to put [`Store::export_file`], and copy it there.
    KeepSaves,
    /// Ask for a file of exported saves.
    OpenSaves,
    /// Ask for a cheat code and its name, starting from these.
    AskCheat {
        code: String,
        name: String,
    },
}

/// What the file picker is open for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Game,
    /// Where to put the saves of so many games.
    Export(usize),
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Library,
    Playing,
    Menu,
    /// The system file picker is open.
    Picking,
    Cheats,
    /// The dialog that asks for a cheat is open.
    Typing,
}

/// Pause-menu items, in order.
const MENU: [&str; 15] = [
    "Resume",
    "Save state",
    "Load state",
    "Restore save",
    "Speed",
    "Cheats",
    "Change game",
    "Reset game",
    "Close the lid",
    "Wide view",
    "Acceleration",
    "Filter",
    "Sound",
    "How to play",
    "Remove game",
];

/// The first-play card, also under "How to play" in the menu.
const TIPS: [&str; 9] = [
    "Buttons: tap or hold them",
    "Touch screen: use your finger",
    "VIEW, sideways: move the screens",
    ">>: speed up (x2, x4, x8)",
    "MENU: save, load, change game",
    "BLOW: shows if a game listens",
    "A gamepad works too.",
    "Your place is kept when you leave.",
    "",
];

pub struct App {
    store: Store,
    settings: Settings,
    machine: Option<Console>,
    /// The game's save file, unless a bad one could not be put aside.
    save: Option<PathBuf>,
    save_checked: Instant,
    screen: Screen,
    asked: Asked,
    menu: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    /// "Remove game" was chosen once: the next time it is meant.
    removing: bool,
    /// The same for "Import saves...".
    importing: bool,
    library: Menu,
    library_roms: Vec<PathBuf>,
    /// Canvas rows under the status bar or the camera.
    top: usize,
    layout: Layout,
    fb: Framebuffer,
    scalers: [Scaler; 2],
    /// The paused game, darkened, as the menus have it behind them.
    behind: Option<Framebuffer>,
    /// Fast-forward: 1 (normal), 2, 4 or 8.
    speed: u32,
    /// The "How to play" card is up; the game waits under it.
    tips: bool,
    pacer: Pacer,
    /// The screen's refreshes, and the frames they ask for while the game
    /// goes by them and not by `pacer`.
    refresh: Refresh,
    refreshed_at: Instant,
    owed: Option<u64>,
    /// Pictures in a row that needed more than one frame.
    hurried: u32,
    fingers: BTreeMap<i32, Finger>,
    /// Where a touch on a menu started, for dragging through long lists.
    drag: Option<(i32, f32, f32)>,
    /// Frames until the lid opens again.
    lid: u64,
    keys: u16,
    stick: u16,
    /// Hidden while a gamepad is in use; a touch brings them back.
    show_touch: bool,
    toast: Option<(String, Instant)>,
    requests: Vec<Request>,
    samples: Vec<i16>,
}

/// Load a state file; the save that it replaces goes to `aside`. A damaged one
/// leaves the game as it was.
fn load_state(m: &mut Console, path: &Path, aside: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|_| "No saved state for this game yet")?;
    m.load_keeping(&bytes, aside)
        .map_err(|e| format!("State not loaded: {e}"))
}

/// Rename a save file that cannot be used to the first free `.sav.old1`, 2...
fn set_aside(file: &Path) -> std::io::Result<()> {
    let free = (1u32..)
        .map(|n| file.with_extension(format!("sav.old{n}")))
        .find(|p| !p.exists());
    std::fs::rename(file, free.expect("a free name"))
}

fn sound_label(on: bool) -> String {
    format!("Sound: {}", if on { "on" } else { "off" })
}

impl App {
    /// Start up: the last game is booted and resumed where it was left.
    pub fn new(root: PathBuf, canvas: (usize, usize)) -> Self {
        let store = Store::new(root);
        let settings = store.load_settings();
        let (cw, ch) = canvas;
        let mut app = App {
            scalers: Default::default(),
            layout: Layout::new(cw, ch, 0, settings.view),
            store,
            settings,
            machine: None,
            save: None,
            save_checked: Instant::now(),
            screen: Screen::Library,
            asked: Asked::Game,
            menu: Menu::new("Paused", Vec::new()),
            cheats: Cheats::default(),
            cheat_menu: Menu::new("Cheats", Vec::new()),
            removing: false,
            importing: false,
            library: Menu::new("Games", Vec::new()),
            library_roms: Vec::new(),
            top: 0,
            fb: Framebuffer::new(cw, ch),
            behind: None,
            speed: 1,
            tips: false,
            pacer: Pacer::new(DS_FPS),
            refresh: Refresh::default(),
            refreshed_at: Instant::now(),
            owed: None,
            hurried: 0,
            fingers: BTreeMap::new(),
            drag: None,
            lid: 0,
            keys: 0,
            stick: 0,
            show_touch: true,
            toast: None,
            requests: Vec::new(),
            samples: Vec::new(),
        };
        // Left behind if the app was closed while the file picker was open.
        let _ = std::fs::remove_file(app.store.export_file());
        app.refresh_menu();
        app.refresh_library();
        if let Some(rom) = app.settings.rom.clone().filter(|r| r.exists()) {
            app.boot(&rom, true);
        }
        app
    }

    /// The window's size in canvas pixels changed (rotation, split screen).
    pub fn resize(&mut self, (cw, ch): (usize, usize)) {
        self.fingers.clear();
        self.fb = Framebuffer::new(cw, ch);
        self.arrange();
    }

    /// The status bar or the camera covers this many canvas rows at the top.
    pub fn set_top(&mut self, top: usize) {
        let top = top.min(self.fb.height() / 10);
        if top != self.top {
            self.top = top;
            self.arrange();
        }
    }

    fn arrange(&mut self) {
        let (cw, ch) = (self.fb.width(), self.fb.height());
        self.layout = Layout::new(cw, ch, self.top, self.settings.view);
        self.behind = None;
    }

    /// What the camera takes; beside a wide display's top it is no matter.
    fn above(&self) -> usize {
        let (cw, ch) = self.layout.canvas;
        if cw > ch { 0 } else { self.top }
    }

    fn next_view(&mut self) {
        self.settings.view = self.settings.view.next();
        self.arrange();
        self.save_settings();
    }

    /// The canvas for a screen of `w` x `h` pixels.
    pub fn canvas_for(w: usize, h: usize) -> (usize, usize) {
        canvas_size(w, h)
    }

    pub fn canvas(&self) -> (usize, usize) {
        self.layout.canvas
    }

    pub fn sound_on(&self) -> bool {
        self.settings.sound
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    /// Sound produced since the last call.
    pub fn take_samples(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.samples)
    }

    pub fn waiting_for_cheat(&self) -> bool {
        self.screen == Screen::Typing
    }

    pub fn waiting_for_picker(&self) -> bool {
        self.screen == Screen::Picking
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh_menu(&mut self) {
        let items = MENU
            .iter()
            .map(|&item| match item {
                "Filter" => format!("Filter: {}", self.settings.filter.label()),
                "Acceleration" => accel::label(self.settings.accel),
                "Wide view" => format!("Wide view: {}", self.settings.view.label()),
                "Sound" => sound_label(self.settings.sound),
                "Speed" => format!("Speed: {}", speed_label(self.speed)),
                "Remove game" if self.removing => "Really remove it?".into(),
                other => other.to_string(),
            })
            .collect();
        self.menu.set_items(items);
    }

    fn refresh_library(&mut self) {
        self.library_roms = self.store.library();
        let mut items = vec!["+ Add a game...".to_string()];
        items.extend(self.library_roms.iter().map(|p| {
            p.file_stem()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        }));
        items.extend(["Export saves...", "Import saves..."].map(String::from));
        self.library.set_items(items);
    }

    /// Let the graphics chip draw 3D, or not, as the settings say.
    fn accelerate(&mut self) {
        let Some(m) = &mut self.machine else { return };
        let wanted = std::mem::take(&mut self.settings.accel);
        if wanted > 0 {
            // A bad driver can take the app down with it. Then the next start
            // must find the setting off.
            let _ = self.store.save_settings(&self.settings);
        }
        match m.accelerate(wanted) {
            Ok(()) => self.settings.accel = wanted,
            Err(e) => self.toast(format!("No acceleration: {e}")),
        }
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.store.save_settings(&self.settings) {
            self.toast(format!("Settings not saved: {e}"));
        }
    }

    /// Load `rom` and play it, from where it was left when `resume`. When it
    /// is no game, none is left running.
    fn boot(&mut self, rom: &Path, resume: bool) -> bool {
        // First, as it may be this very game that is running. Then it goes:
        // two large ones may not fit the phone's memory.
        if !self.keep_place() {
            return false;
        }
        self.machine = None;
        self.screen = Screen::Library;
        let mut m = match ezds::romzip::read(rom).and_then(Console::from_rom) {
            Ok(m) => m,
            Err(e) => {
                self.toast(format!("Not a game this can run: {e}"));
                return false;
            }
        };
        self.toast = None;
        let save = self.store.save(rom);
        let mut keep = true;
        if let Err(e) = m.read_backup(&save) {
            // The game will write its own: never over this one.
            keep = set_aside(&save).is_ok();
            self.toast(format!("Game save not loaded: {e}"));
        }
        self.cheats = std::fs::read(self.store.cheats(rom))
            .map(|text| Cheats::from_text(&String::from_utf8_lossy(&text)))
            .unwrap_or_default();
        m.set_cheats(self.cheats.codes());
        let place = self.store.resume(rom);
        let stale = self.store.place_is_old(rom);
        let aside = self.store.replaced(rom);
        if resume && keep && !stale && load_state(&mut m, &place, &aside).is_ok() {
            self.toast("Resumed where you left off");
        }
        m.set_clock(local_time());
        self.save = keep.then_some(save);
        self.machine = Some(m);
        self.settings.rom = Some(rom.to_path_buf());
        self.accelerate();
        self.save_settings();
        self.store.touch(rom);
        self.screen = Screen::Playing;
        self.behind = None;
        self.fingers.clear();
        self.keys = 0;
        self.lid = 0;
        self.set_speed(1);
        if !self.settings.tips_seen {
            self.tips = true;
        }
        true
    }

    /// Run at `speed` times the console's own rate.
    fn set_speed(&mut self, speed: u32) {
        self.speed = speed;
        self.pacer = Pacer::new(DS_FPS * speed as f64);
        self.owed = None;
    }

    fn step_speed(&mut self) {
        self.set_speed(next_speed(self.speed));
        let sound = if self.speed > 1 && self.settings.sound {
            " (sound off)"
        } else {
            ""
        };
        self.toast(format!("Speed: {}{sound}", speed_label(self.speed)));
    }

    fn close_tips(&mut self) {
        if self.tips {
            self.tips = false;
            self.settings.tips_seen = true;
            self.save_settings();
            self.pacer.reset();
        }
    }

    /// Write the game's own save if it changed.
    fn write_save(&mut self) -> bool {
        self.save_checked = Instant::now();
        if let (Some(m), Some(path)) = (&mut self.machine, &self.save)
            && let Err(e) = m.write_backup(path)
        {
            self.toast(format!("Game save not written: {e}"));
            return false;
        }
        true
    }

    /// Write the save, then where the game is: it must be the newer.
    fn keep_place(&mut self) -> bool {
        let saved = self.write_save();
        if let (Some(m), Some(rom)) = (&self.machine, &self.settings.rom)
            && let Err(e) = write_file(&self.store.resume(rom), &m.save())
        {
            self.toast(format!("Could not keep your place: {e}"));
            return false;
        }
        saved
    }

    /// The app is going to the background (or away): keep everything.
    pub fn suspend(&mut self) {
        self.keep_place();
        if self.screen == Screen::Playing {
            self.open_menu();
        }
        self.fingers.clear();
        self.keys = 0;
        self.stick = 0;
    }

    /// Back from the background.
    pub fn resume(&mut self) {
        if let Some(m) = &mut self.machine {
            m.set_clock(local_time());
        }
        self.pacer.reset();
        self.refresh = Refresh::default();
        self.owed = None;
    }

    /// The screen refreshed, at `at` nanoseconds on its clock.
    pub fn refreshed(&mut self, at: i64) {
        self.refreshed_at = Instant::now();
        let due = self.refresh.at(at).filter(|_| self.speed == 1);
        if due.is_none() && self.owed.is_some() {
            self.pacer.reset();
        }
        self.owed = due.map(|n| n + self.owed.unwrap_or(0));
    }

    /// The game goes by the screen: there is nothing to do before the next
    /// [`App::refreshed`].
    pub fn follows_screen(&self) -> bool {
        self.owed.is_some()
    }

    /// Run the frames that are due, if a game is playing. Returns whether
    /// there is a new picture.
    pub fn tick(&mut self) -> bool {
        if self.screen != Screen::Playing || self.tips {
            return false;
        }
        if self.owed.is_some() && self.refreshed_at.elapsed() > Duration::from_millis(250) {
            // The refreshes stopped coming.
            self.owed = None;
            self.pacer.reset();
        }
        let (pad, pen) = self.input();
        let Some(m) = self.machine.as_mut() else {
            return false;
        };
        let lid = if self.lid > 0 { Button::LID } else { 0 };
        m.set_pad(pad | lid);
        m.set_touch(pen);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.speed == 1 && self.settings.sound;
        m.set_capture(audible);
        // A few frames at most per pass, so input stays fresh at any speed.
        let due = match &mut self.owed {
            Some(owed) => std::mem::take(owed),
            None => self.pacer.due(),
        };
        let most = LATE * u64::from(self.speed);
        if let Some(owed) = &mut self.owed {
            match due {
                0 => (),
                1 => self.hurried = 0,
                _ => self.hurried += 1,
            }
            if self.hurried <= CATCH_UP {
                *owed = due.saturating_sub(most);
            }
        }
        let due = due.min(most);
        for _ in 0..due {
            m.run_frame();
            if m.frame().number.is_multiple_of(60) {
                // Sped up or not, the game keeps the right time.
                m.set_clock(local_time());
            }
        }
        self.pacer.ran(due);
        self.lid = self.lid.saturating_sub(due);
        self.layout.listens = m.listens();
        if audible {
            m.drain_into(&mut self.samples);
        }
        for f in self.fingers.values_mut() {
            f.frames += due;
        }
        self.lift();
        if self.save_checked.elapsed() >= Duration::from_secs(1) {
            self.write_save();
        }
        due > 0
    }

    /// Sleep until the next frame is due (only while playing).
    pub fn wait(&mut self) {
        if self.playing() && !self.follows_screen() {
            self.pacer.wait();
        }
    }

    /// A game is running (not paused, not under the "How to play" card).
    pub fn playing(&self) -> bool {
        self.screen == Screen::Playing && !self.tips
    }

    /// The buttons that the touch controls and gamepad hold, and the stylus.
    fn input(&self) -> (u16, Option<(u8, u8)>) {
        let (mut pad, mut pen) = (self.keys | self.stick, None);
        for f in self.fingers.values() {
            let (x, y) = f.at;
            if f.pen {
                pen = Some(self.layout.screens[1].pixel(x, y));
            } else {
                pad |= self.layout.buttons_at(x, y);
            }
        }
        (pad, pen)
    }

    /// Forget lifted fingers that the game has seen for long enough.
    fn lift(&mut self) {
        self.fingers.retain(|_, f| !f.up || f.frames < TAP);
    }

    // Input.

    pub fn touch(&mut self, t: Touch) {
        match self.screen {
            Screen::Playing => self.touch_game(t),
            Screen::Menu | Screen::Library | Screen::Cheats => self.touch_menu(t),
            Screen::Picking | Screen::Typing => {}
        }
    }

    fn touch_game(&mut self, t: Touch) {
        if self.tips {
            // Any tap puts the card away.
            if let Touch::Up { .. } = t {
                self.close_tips();
            }
            return;
        }
        match t {
            Touch::Down { id, x, y } => {
                let on_screen = self.layout.screens[1].contains(x, y);
                // A gamepad player may use the touch screen, all of it; a
                // touch elsewhere brings the buttons back.
                self.show_touch |= !on_screen;
                if self.show_touch {
                    if self.layout.on_menu(x, y) {
                        return self.open_menu();
                    }
                    if self.layout.on_fast(x, y) {
                        return self.step_speed();
                    }
                    if self.layout.on_view(x, y) {
                        return self.next_view();
                    }
                }
                // The buttons lie over the screens, so they come first.
                let pen = on_screen && !(self.show_touch && self.layout.on_button(x, y));
                let finger = Finger {
                    at: (x, y),
                    pen,
                    frames: 0,
                    up: false,
                };
                self.fingers.insert(id, finger);
            }
            Touch::Move { id, x, y } => {
                if let Some(f) = self.fingers.get_mut(&id) {
                    f.at = (x, y);
                }
            }
            Touch::Up { id, .. } => {
                if let Some(f) = self.fingers.get_mut(&id) {
                    f.up = true;
                }
                self.lift();
            }
            Touch::Cancel => self.fingers.clear(),
        }
    }

    fn touch_menu(&mut self, t: Touch) {
        let menu = match self.screen {
            Screen::Menu => &mut self.menu,
            Screen::Cheats => &mut self.cheat_menu,
            _ => &mut self.library,
        };
        let row = draw::line_height(overlay::text_scale(&self.layout)) as f32;
        let event = match t {
            Touch::Down { id, x, y } => {
                self.drag = Some((id, y, y));
                menu.mouse(x as i32, y as i32, false)
            }
            Touch::Move { id, y, .. } => {
                // Dragging moves through the list a row at a time.
                if let Some((d, _, last)) = &mut self.drag
                    && *d == id
                {
                    while y - *last >= row {
                        menu.key(UiKey::Up);
                        *last += row;
                    }
                    while *last - y >= row {
                        menu.key(UiKey::Down);
                        *last -= row;
                    }
                }
                Event::None
            }
            Touch::Up { id, x, y } => {
                // A tap (not a drag) on an item chooses it.
                let tap =
                    matches!(self.drag, Some((d, start, _)) if d == id && (y - start).abs() < row);
                self.drag = None;
                if tap {
                    menu.mouse(x as i32, y as i32, true)
                } else {
                    Event::None
                }
            }
            Touch::Cancel => {
                self.drag = None;
                Event::None
            }
        };
        self.menu_event(event);
    }

    /// A gamepad or keyboard button went down or up. Returns whether it
    /// was used (an unused Back lets the system close the app).
    pub fn key(&mut self, k: Key, down: bool) -> bool {
        // The phone's own Back button is not a sign of a gamepad.
        if k != Key::Back {
            self.show_touch = false;
        }
        if self.screen == Screen::Playing && self.tips {
            if down {
                self.close_tips();
            }
            return true;
        }
        if self.screen == Screen::Playing {
            let bit = match k {
                Key::Up => Button::UP,
                Key::Down => Button::DOWN,
                Key::Left => Button::LEFT,
                Key::Right => Button::RIGHT,
                Key::South => Button::B,
                Key::East => Button::A,
                Key::West => Button::Y,
                Key::North => Button::X,
                Key::L => Button::L,
                Key::R => Button::R,
                Key::Start => Button::START,
                Key::Select => Button::SELECT,
                Key::Back => {
                    if down {
                        self.open_menu();
                    }
                    return true;
                }
                Key::Speed => {
                    if down {
                        self.step_speed();
                    }
                    return true;
                }
            };
            if down {
                self.keys |= bit;
            } else {
                self.keys &= !bit;
            }
            return true;
        }
        if !down {
            return true;
        }
        let ui = match k {
            Key::Up => UiKey::Up,
            Key::Down => UiKey::Down,
            Key::South | Key::Start => UiKey::Enter,
            Key::East | Key::Back => UiKey::Escape,
            _ => return true,
        };
        match self.screen {
            Screen::Menu => {
                let e = self.menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Library => {
                if ui == UiKey::Escape && self.machine.is_none() {
                    // Nothing to go back to: let the system close the app.
                    return false;
                }
                let e = self.library.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Cheats => {
                let e = self.cheat_menu.key(ui);
                self.menu_event(e);
                true
            }
            Screen::Playing | Screen::Picking | Screen::Typing => true,
        }
    }

    /// A stick or hat, -1 to 1 on each axis.
    pub fn stick(&mut self, x: f32, y: f32) {
        let mut dirs = 0;
        if x < -0.5 {
            dirs |= Button::LEFT;
        } else if x > 0.5 {
            dirs |= Button::RIGHT;
        }
        if y < -0.5 {
            dirs |= Button::UP;
        } else if y > 0.5 {
            dirs |= Button::DOWN;
        }
        let pressed = dirs & !self.stick;
        self.show_touch &= dirs == 0;
        self.stick = dirs;
        // In the menus a push moves the selection once.
        if self.screen != Screen::Playing {
            if pressed & Button::UP != 0 {
                self.key(Key::Up, true);
            }
            if pressed & Button::DOWN != 0 {
                self.key(Key::Down, true);
            }
        }
    }

    /// The file picker closed.
    pub fn picked(&mut self, p: Picked) {
        self.screen = Screen::Library;
        if self.asked != Asked::Game {
            return self.picked_saves(p);
        }
        match p {
            Picked::File(path) => {
                // Its place may still be here, from before it was removed.
                if !self.boot(&path, true) && self.machine.is_none() {
                    // Not something this can run: do not keep the copy.
                    let _ = std::fs::remove_file(&path);
                }
                self.refresh_library();
            }
            Picked::Cancelled => {}
            Picked::Failed(e) => self.toast(format!("Could not open that file: {e}")),
        }
    }

    /// The file picker closed, after "Export saves..." or "Import saves...".
    fn picked_saves(&mut self, p: Picked) {
        match (self.asked, p) {
            (Asked::Export(games), Picked::File(_)) => {
                self.toast(format!("Saves exported. Games: {games}"));
            }
            (Asked::Import, Picked::File(file)) => {
                self.import_saves(&file);
                let _ = std::fs::remove_file(file);
            }
            (_, Picked::Failed(e)) => self.toast(format!("That did not work: {e}")),
            _ => {}
        }
        let _ = std::fs::remove_file(self.store.export_file());
    }

    fn export_saves(&mut self) {
        if !self.keep_place() {
            return;
        }
        match self.store.export() {
            Ok(0) => self.toast("There are no saves yet"),
            Ok(games) => self.ask(Asked::Export(games), Request::KeepSaves),
            Err(e) => self.toast(format!("Saves not exported: {e}")),
        }
    }

    fn import_saves(&mut self, file: &Path) {
        // The game goes, or it would write its own save over the new one.
        if !self.keep_place() {
            return;
        }
        let rom = self.settings.rom.clone();
        let playing = self.machine.take().is_some();
        let message = match self.store.import(file) {
            Ok(games) => format!("Saves imported. Games: {games}"),
            Err(e) => format!("Saves not imported: {e}"),
        };
        if let Some(rom) = rom.filter(|_| playing) {
            self.boot(&rom, true);
            self.screen = Screen::Library;
        }
        self.toast(message);
    }

    fn ask(&mut self, asked: Asked, request: Request) {
        self.asked = asked;
        self.screen = Screen::Picking;
        self.requests.push(request);
    }

    /// The dialog for a cheat closed: the code and the name, or nothing.
    pub fn typed_cheat(&mut self, typed: Option<(String, String)>) {
        self.show_cheats();
        let Some((code, name)) = typed else { return };
        match self.cheats.add(&code, &name) {
            Ok(()) => self.cheats_changed(),
            Err(e) => {
                // Ask again, with what was typed.
                self.toast(e);
                self.screen = Screen::Typing;
                self.requests.push(Request::AskCheat { code, name });
            }
        }
    }

    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }

    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.toast = None; // "Not a code" has been put right.
        if let (Some(m), Some(rom)) = (&mut self.machine, &self.settings.rom) {
            m.set_cheats(self.cheats.codes());
            if let Err(e) = write_file(&self.store.cheats(rom), self.cheats.to_text().as_bytes()) {
                self.toast(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }

    fn open_menu(&mut self) {
        self.fingers.clear();
        self.keys = 0;
        self.menu.selected = 0;
        self.removing = false;
        self.refresh_menu();
        self.screen = Screen::Menu;
    }

    fn menu_event(&mut self, e: Event) {
        let games = self.library_roms.len();
        let sure = match e {
            Event::Activate(i) => std::mem::replace(&mut self.importing, i == games + 2),
            _ => self.importing,
        };
        match (self.screen, e) {
            (Screen::Menu, Event::Cancel) => self.play(),
            (Screen::Menu, Event::Activate(i)) => self.menu_item(i),
            (Screen::Cheats, Event::Cancel) => {
                if self.cheats.back() {
                    self.show_cheats();
                } else {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Cheats, Event::Activate(i)) => match self.cheats.choose(i) {
                Choice::Changed => self.cheats_changed(),
                Choice::Add => {
                    self.screen = Screen::Typing;
                    self.requests.push(Request::AskCheat {
                        code: String::new(),
                        name: String::new(),
                    });
                }
                Choice::Nothing => self.show_cheats(),
            },
            (Screen::Library, Event::Cancel) => {
                if self.machine.is_some() {
                    self.screen = Screen::Menu;
                }
            }
            (Screen::Library, Event::Activate(0)) => {
                self.ask(Asked::Game, Request::OpenPicker);
            }
            (Screen::Library, Event::Activate(i)) if i == games + 1 => self.export_saves(),
            (Screen::Library, Event::Activate(i)) if i == games + 2 => {
                if sure || !self.store.has_saves() {
                    self.importing = false;
                    self.ask(Asked::Import, Request::OpenSaves);
                } else {
                    self.toast("Replaces saves you have. Tap again");
                }
            }
            (Screen::Library, Event::Activate(i)) => {
                if let Some(rom) = self.library_roms.get(i - 1).cloned() {
                    self.boot(&rom, true);
                    self.refresh_library();
                }
            }
            _ => {}
        }
    }

    fn play(&mut self) {
        if self.machine.is_some() {
            self.screen = Screen::Playing;
            self.pacer.reset();
        }
    }

    /// Menu items by name, so their order can change freely.
    fn item(i: usize) -> Option<&'static str> {
        MENU.get(i).copied()
    }

    fn show_library(&mut self) {
        self.importing = false;
        self.refresh_library();
        self.library.selected = 0;
        self.screen = Screen::Library;
    }

    /// Delete the app's copy of the running game. Its saves stay.
    fn remove_game(&mut self) {
        self.removing = false;
        // A save that cannot be written now would be lost with the game.
        let Some(rom) = self.settings.rom.clone().filter(|_| self.keep_place()) else {
            return self.refresh_menu();
        };
        if let Err(e) = std::fs::remove_file(&rom) {
            self.toast(format!("Not removed: {e}"));
            return self.refresh_menu();
        }
        self.machine = None;
        self.behind = None;
        self.settings.rom = None;
        self.save_settings();
        self.show_library();
    }

    fn menu_item(&mut self, i: usize) {
        let rom = self.settings.rom.clone();
        let sure = std::mem::replace(&mut self.removing, Self::item(i) == Some("Remove game"));
        match Self::item(i) {
            Some("Resume") => self.play(),
            Some("Save state") => {
                if let (Some(m), Some(rom)) = (&self.machine, &rom) {
                    match write_file(&self.store.state(rom), &m.save()) {
                        Ok(()) => self.toast("State saved"),
                        Err(e) => self.toast(format!("State not saved: {e}")),
                    }
                }
                self.play();
            }
            Some("Load state") => {
                if let (Some(m), Some(rom)) = (&mut self.machine, &rom) {
                    let loaded = load_state(m, &self.store.state(rom), &self.store.replaced(rom));
                    match loaded {
                        Ok(()) => {
                            m.set_clock(local_time());
                            self.toast("State loaded");
                        }
                        Err(e) => self.toast(e),
                    }
                }
                self.play();
            }
            Some("Restore save") => {
                if let (Some(m), Some(rom)) = (&mut self.machine, &rom) {
                    match m.swap_backup(&self.store.replaced(rom)) {
                        Ok(()) => {
                            m.set_clock(local_time());
                            self.toast("The other save is back. Game reset");
                        }
                        Err(e) => self.toast(e),
                    }
                }
                self.play();
            }
            Some("Speed") => {
                self.set_speed(next_speed(self.speed));
                self.refresh_menu();
            }
            Some("Cheats") => {
                self.cheats.open();
                self.cheat_menu.selected = 0;
                self.show_cheats();
            }
            Some("How to play") => {
                self.tips = true;
                self.screen = Screen::Playing;
            }
            Some("Reset game") => {
                if let Some(m) = &mut self.machine {
                    let message = m.reset().err().unwrap_or("Game reset".into());
                    m.set_clock(local_time());
                    self.toast(message);
                }
                self.play();
            }
            Some("Change game") => self.show_library(),
            Some("Remove game") if !sure => {
                self.toast("Your saves stay. Tap again to remove it");
                self.refresh_menu();
            }
            Some("Remove game") => self.remove_game(),
            Some("Filter") => {
                self.settings.filter = self.settings.filter.next();
                self.behind = None;
                self.save_settings();
                self.refresh_menu();
            }
            Some("Acceleration") => {
                self.settings.accel = accel::next(self.settings.accel);
                self.accelerate();
                self.save_settings();
                self.refresh_menu();
            }
            Some("Close the lid") => {
                self.lid = LID_FRAMES;
                self.toast("The lid is closed for a moment");
                self.play();
            }
            Some("Wide view") => {
                self.next_view();
                self.refresh_menu();
            }
            Some("Sound") => {
                self.settings.sound = !self.settings.sound;
                self.save_settings();
                self.refresh_menu();
            }
            _ => {}
        }
    }

    // Drawing.

    /// The message to show, until its time is over.
    fn message(&mut self) -> Option<String> {
        self.toast
            .take_if(|(_, at)| at.elapsed() > Duration::from_secs(3));
        self.toast.as_ref().map(|(text, _)| text.clone())
    }

    /// The game's picture as it stands.
    fn picture(&self, pressed: Option<u16>, message: Option<String>) -> Option<Scene> {
        let frame = self.machine.as_ref()?.frame();
        let (pixels, finer) = if frame.scale > 1 {
            (frame.fine.clone(), frame.scale)
        } else {
            (frame.pixels.clone().into(), 1)
        };
        Some(Scene {
            layout: self.layout,
            pixels,
            finer,
            filter: self.settings.filter,
            pressed,
            speed: self.speed,
            message,
            top: self.above(),
        })
    }

    /// The running game, to be drawn on another thread. None while there is
    /// a menu or a card to [`App::draw`].
    pub fn scene(&mut self) -> Option<Scene> {
        if !self.playing() {
            return None;
        }
        self.behind = None;
        let message = self.message();
        self.picture(self.show_touch.then(|| self.input().0), message)
    }

    /// Everything but a running game, `canvas()` pixels.
    pub fn draw(&mut self) -> &Framebuffer {
        let (scale, ch) = (overlay::text_scale(&self.layout), self.layout.canvas.1);
        let game = self.screen != Screen::Library && self.draw_behind();
        let rows = (ch.saturating_sub(40 * scale) / draw::line_height(scale)).clamp(3, 20);
        match self.screen {
            Screen::Playing => {
                let lines = TIPS.iter().copied().chain(["Tap to play"]);
                let mut card = Menu::new("How to play", lines.map(String::from).collect());
                card.highlight = false;
                card.draw(&mut self.fb, TIPS.len() + 1, scale, true);
            }
            Screen::Menu => {
                self.menu.min_width = draw::text_width("Wide view: side by side", scale);
                self.menu.draw(&mut self.fb, rows, scale, true);
            }
            Screen::Cheats | Screen::Typing => {
                self.cheat_menu.min_width = draw::text_width("Remove a code...", scale);
                self.cheat_menu.draw(&mut self.fb, rows, scale, true);
            }
            Screen::Library => self.draw_library(),
            Screen::Picking => {
                if !game {
                    self.draw_library();
                }
                self.banner(match self.asked {
                    Asked::Game => "Pick a .nds or .zip file...",
                    Asked::Export(_) => "Choose where to keep them...",
                    Asked::Import => "Pick your file of saves...",
                });
            }
        }
        let top = self.above();
        if let Some(text) = self.message() {
            overlay::message(&mut self.fb, &self.layout, top, &text);
        }
        &self.fb
    }

    /// Draw the paused game, darkened. Returns whether there is one.
    fn draw_behind(&mut self) -> bool {
        if self.behind.is_none() {
            let Some(scene) = self.picture(None, None) else {
                return false;
            };
            let (cw, ch) = self.layout.canvas;
            let mut fb = Framebuffer::new(cw, ch);
            scene.draw(&mut fb, &mut self.scalers);
            draw::shade(&mut fb, 0, 0, cw, ch, color::BG, 170);
            self.behind = Some(fb);
        }
        if let Some(fb) = &self.behind {
            self.fb.pixels_mut().copy_from_slice(fb.as_u32_slice());
        }
        true
    }

    fn draw_library(&mut self) {
        let ((cw, ch), scale) = (self.layout.canvas, overlay::text_scale(&self.layout));
        self.fb.clear(color::BG);
        let mut centred = |y: usize, text: &str, rgb, scale| {
            let x = cw.saturating_sub(draw::text_width(text, scale)) / 2;
            draw::text(&mut self.fb, x as i32, y as i32, text, rgb, scale);
            y + draw::line_height(scale)
        };
        // A wide display has no rows to spare.
        let big = if cw > ch { scale } else { scale * 2 };
        let mut y = centred(
            // Below where messages appear, if there is room.
            if cw > ch {
                6 * scale
            } else {
                self.top + 28 * scale
            },
            "ezds",
            color::ACCENT,
            big,
        );
        if cw <= ch {
            y = centred(
                y,
                concat!("Nintendo DS emulator ", env!("CARGO_PKG_VERSION")),
                color::DIM,
                scale,
            );
        }
        if self.library_roms.is_empty() {
            y += 8 * scale;
            for line in [
                "Your games appear here.",
                "Tap + Add a game and pick",
                "a .nds or .zip file.",
            ] {
                y = centred(y, line, color::TEXT, scale);
            }
        }
        // The list is in the middle: leave as much below it as above.
        let rows = (ch.saturating_sub(2 * y + 30 * scale) / draw::line_height(scale)).clamp(3, 20);
        self.library.min_width = (cw * 3 / 4).min(draw::text_width("x", scale) * 40);
        self.library.draw(&mut self.fb, rows, scale, false);
    }

    fn banner(&mut self, msg: &str) {
        let ((cw, ch), scale) = (self.layout.canvas, overlay::text_scale(&self.layout));
        let w = (draw::text_width(msg, scale) + 16 * scale).min(cw);
        let h = draw::line_height(scale) + 10 * scale;
        let (x, y) = (((cw - w) / 2) as i32, ((ch - h) / 2) as i32);
        draw::panel(&mut self.fb, x, y, w, h, false);
        let (x, y) = (x + 8 * scale as i32, y + 6 * scale as i32);
        draw::text(&mut self.fb, x, y, msg, color::TEXT, scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::View;
    use ezds::console::counting_rom;
    use ezds::video::Filter;

    const TALL: (usize, usize) = (1080, 2400);
    const WIDE: (usize, usize) = (2400, 1080);
    /// Memory the test game leaves alone.
    const SPOT: u32 = 0x0220_0000;

    /// A folder of its own, gone after the test.
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_store(name: &str) -> Dir {
        let dir =
            std::env::temp_dir().join(format!("ezds-android-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("roms")).unwrap();
        Dir(dir)
    }

    /// The app playing a game.
    fn playing(name: &str, canvas: (usize, usize)) -> (Dir, PathBuf, App) {
        let dir = temp_store(name);
        let rom = dir.0.join("roms/tiny.nds");
        std::fs::write(&rom, counting_rom()).unwrap();
        let mut app = App::new(dir.0.clone(), canvas);
        app.settings.tips_seen = true;
        assert!(app.boot(&rom, false));
        (dir, rom, app)
    }

    fn game(app: &mut App) -> &mut Console {
        app.machine.as_mut().unwrap()
    }
    fn frames(app: &App) -> u64 {
        app.machine.as_ref().unwrap().frame().number
    }
    fn choose(app: &mut App, item: &str) {
        app.open_menu();
        app.menu_item(MENU.iter().position(|&m| m == item).unwrap());
    }
    fn down(app: &mut App, id: i32, (x, y): (f32, f32)) {
        app.touch(Touch::Down { id, x, y });
    }
    fn tap(app: &mut App, id: i32, (x, y): (f32, f32)) {
        app.touch(Touch::Down { id, x, y });
        app.touch(Touch::Up { id, x, y });
    }
    fn save_file(app: &App, rom: &Path) -> Vec<u8> {
        std::fs::read(app.store.save(rom)).unwrap()
    }

    #[test]
    fn simultaneous_touch_and_button() {
        for size in [TALL, WIDE] {
            let (_dir, _, mut app) = playing(&format!("both{}", size.0), size);
            for _ in View::ALL {
                app.next_view();
                let s = app.layout.screens[1];
                let point = |x: f32, y: f32| {
                    (
                        s.x as f32 + s.w as f32 * x / 256.0,
                        s.y as f32 + s.h as f32 * y / 192.0,
                    )
                };
                down(&mut app, 0, point(100.5, 63.5));
                let a = app.layout.a;
                down(&mut app, 1, (a.x, a.y));
                assert_eq!(app.input(), (Button::A, Some((100, 63))));
                // The stylus stops at the edge, and presses no buttons.
                let (x, y) = point(300.0, -9.0);
                app.touch(Touch::Move { id: 0, x, y });
                assert_eq!(app.input(), (Button::A, Some((255, 0))));
                app.touch(Touch::Cancel);
                assert_eq!(app.input(), (0, None));
            }
        }
    }

    #[test]
    fn a_short_tap_lasts_a_few_frames() {
        let (_dir, _, mut app) = playing("tap", TALL);
        let a = app.layout.a;
        tap(&mut app, 0, (a.x, a.y));
        for _ in 0..TAP {
            app.lift();
            assert_eq!(app.input().0, Button::A);
            app.fingers.get_mut(&0).unwrap().frames += 1;
        }
        app.lift();
        assert_eq!(app.input(), (0, None));
    }

    #[test]
    fn a_gamepad_hides_the_buttons_and_leaves_the_whole_touch_screen() {
        let (_dir, _, mut app) = playing("pad", WIDE);
        app.settings.view = View::BigTouch;
        app.arrange();
        let d = app.layout.dpad;
        assert!(app.layout.screens[1].contains(d.x, d.y), "under the D-pad");
        for (k, b) in [
            (Key::South, Button::B),
            (Key::East, Button::A),
            (Key::West, Button::Y),
            (Key::North, Button::X),
        ] {
            app.key(k, true);
            assert_eq!(app.input().0, b);
            app.key(k, false);
        }
        assert!(app.scene().unwrap().pressed.is_none());
        down(&mut app, 1, (d.x + d.r * 0.8, d.y));
        assert!(matches!(app.input(), (0, Some(_))));
        // A touch beside it brings them back.
        app.touch(Touch::Cancel);
        let a = app.layout.a;
        let beside = if app.layout.screens[1].contains(a.x, a.y) {
            (WIDE.0 as f32 - 2.0, 2.0)
        } else {
            (a.x, a.y)
        };
        down(&mut app, 1, beside);
        assert!(app.show_touch);
        app.touch(Touch::Cancel);
        down(&mut app, 1, (d.x + d.r * 0.8, d.y));
        assert_eq!(app.input(), (Button::RIGHT, None));
    }

    #[test]
    fn the_menu_button_pauses_and_back_resumes() {
        let (_dir, _, mut app) = playing("pause", WIDE);
        let a = app.layout.a;
        down(&mut app, 1, (a.x, a.y));
        let m = app.layout.menu;
        down(&mut app, 3, ((m.x + 4) as f32, (m.y + 4) as f32));
        assert_eq!(
            (app.screen, app.input().0),
            (Screen::Menu, 0),
            "it lets go of everything"
        );
        assert!(app.scene().is_none() && !app.tick());
        app.key(Key::Back, true);
        assert!(app.playing() && app.show_touch);
        app.key(Key::Back, true);
        assert_eq!(app.screen, Screen::Menu);
    }

    #[test]
    fn a_reset_and_a_change_of_games_keep_the_save_and_the_place() {
        let (dir, rom, mut app) = playing("change", WIDE);
        game(&mut app).change_backup(&[7; 512]);
        game(&mut app).run_frame();
        choose(&mut app, "Reset game");
        assert_eq!((frames(&app), app.playing()), (0, true));
        assert_eq!(game(&mut app).backup(), [7; 512]);
        game(&mut app).run_frame();
        let other = dir.0.join("roms/other.nds");
        std::fs::copy(&rom, &other).unwrap();
        app.boot(&other, true);
        assert!(game(&mut app).backup() != [7; 512], "each game has its own");
        app.boot(&rom, true);
        assert_eq!(game(&mut app).backup(), [7; 512]);
        assert_eq!((save_file(&app, &rom), frames(&app)), (vec![7; 512], 1));
        // The library has the one played last first.
        assert_eq!(app.store.library()[0], rom);
    }

    #[test]
    fn a_save_newer_than_the_place_kept_wins() {
        let (dir, rom, mut app) = playing("crash", WIDE);
        game(&mut app).run_frame();
        app.suspend();
        // Nothing newer: go on from there.
        let mut app = App::new(dir.0.clone(), WIDE);
        assert_eq!(frames(&app), 1);
        // A save, and then the phone dies.
        std::thread::sleep(Duration::from_millis(20));
        game(&mut app).change_backup(&[7; 512]);
        app.write_save();
        drop(app);
        let mut app = App::new(dir.0.clone(), WIDE);
        assert_eq!(game(&mut app).backup(), [7; 512]);
        assert_eq!(
            (save_file(&app, &rom)[0], frames(&app)),
            (7, 0),
            "from the title, with the save"
        );
    }

    #[test]
    fn a_save_that_could_not_be_written_is_tried_again() {
        let (dir, rom, mut app) = playing("full", WIDE);
        // A file where the folder should be.
        std::fs::write(dir.0.join("saves"), b"").unwrap();
        game(&mut app).change_backup(&[7; 512]);
        assert!(!app.write_save() && app.toast.is_some());
        // Nor is the game left then.
        assert!(!app.boot(&rom, true) && app.machine.is_some());
        std::fs::remove_file(dir.0.join("saves")).unwrap();
        assert!(app.write_save());
        assert_eq!(save_file(&app, &rom), [7; 512]);
    }

    #[test]
    fn a_save_file_that_cannot_be_one_is_kept_aside() {
        let (_dir, rom, mut app) = playing("misfit", WIDE);
        let file = app.store.save(&rom);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for n in [1u64, 2] {
            app.machine = None;
            std::fs::File::create(&file)
                .unwrap()
                .set_len((1 << 26) + n)
                .unwrap();
            app.boot(&rom, false);
            game(&mut app).change_backup(&[7; 512]);
            app.write_save();
            assert_eq!(save_file(&app, &rom), [7; 512]);
            let aside = file.with_extension(format!("sav.old{n}"));
            assert_eq!(std::fs::metadata(aside).unwrap().len(), (1 << 26) + n);
        }
    }

    #[test]
    fn cheats_are_asked_for_used_and_kept() {
        let (dir, _, mut app) = playing("cheats", WIDE);
        choose(&mut app, "Cheats");
        app.draw();
        app.key(Key::South, true);
        let ask = |code: &str, name: &str| Request::AskCheat {
            code: code.into(),
            name: name.into(),
        };
        assert_eq!(app.take_requests(), [ask("", "")]);
        assert!(app.waiting_for_cheat());
        app.draw();
        // A mistyped code comes back to be put right.
        app.typed_cheat(Some(("0220".into(), "Lives".into())));
        assert_eq!(app.take_requests(), [ask("0220", "Lives")]);
        assert!(app.toast.is_some());
        app.typed_cheat(Some(("02200000 00000045".into(), "Lives".into())));
        assert_eq!(app.cheat_menu.items[0], "[x] Lives");
        assert!(app.toast.is_none());
        game(&mut app).run_frame();
        assert_eq!(game(&mut app).peek(SPOT), 0x45);
        // Cancelling changes nothing, and Back leaves.
        app.typed_cheat(None);
        assert_eq!(app.screen, Screen::Cheats);
        app.key(Key::Back, true);
        assert_eq!(app.screen, Screen::Menu);
        // Still there after a reset, and in the next launch.
        choose(&mut app, "Reset game");
        app.suspend();
        let mut app = App::new(dir.0.clone(), TALL);
        game(&mut app).poke(SPOT, 0);
        game(&mut app).run_frame();
        assert_eq!(game(&mut app).peek(SPOT), 0x45);
    }

    #[test]
    fn first_launch_shows_the_library_and_asks_for_the_picker() {
        let dir = temp_store("first");
        let mut app = App::new(dir.0.clone(), WIDE);
        assert_eq!(app.screen, Screen::Library);
        app.draw();
        assert!(app.key(Key::South, true));
        assert_eq!(app.take_requests(), [Request::OpenPicker]);
        assert!(app.waiting_for_picker());
        app.draw();
        app.picked(Picked::Cancelled);
        assert_eq!(app.screen, Screen::Library);
        // Back with no game lets the system close the app.
        assert!(!app.key(Key::Back, true));
    }

    #[test]
    fn a_picked_game_plays_and_is_resumed_next_launch() {
        let dir = temp_store("resume");
        let rom = dir.0.join("roms/tiny.nds");
        std::fs::write(&rom, counting_rom()).unwrap();
        let mut app = App::new(dir.0.clone(), TALL);
        app.key(Key::South, true);
        app.picked(Picked::File(rom.clone()));
        // The first game opens with the "How to play" card; a tap closes it
        // for good.
        assert!(!app.playing());
        app.draw();
        tap(&mut app, 1, (10.0, 10.0));
        assert!(app.playing());
        std::thread::sleep(Duration::from_millis(60));
        app.tick();
        let before = frames(&app);
        assert!(before > 0);
        app.suspend();
        assert_eq!(app.screen, Screen::Menu);

        let app = App::new(dir.0.clone(), TALL);
        assert!(app.playing(), "boots the last game, without the card");
        assert_eq!(frames(&app), before, "where it was left");
    }

    #[test]
    fn a_file_that_is_not_a_game_is_refused_and_removed() {
        let dir = temp_store("junk");
        let junk = dir.0.join("roms/notes.nds");
        std::fs::write(&junk, b"hello").unwrap();
        let mut app = App::new(dir.0.clone(), WIDE);
        app.key(Key::South, true);
        app.picked(Picked::File(junk.clone()));
        assert!(app.machine.is_none() && app.toast.is_some() && !junk.exists());
    }

    #[test]
    fn a_save_replaced_by_a_state_comes_back_from_the_menu() {
        let (_dir, rom, mut app) = playing("replaced", WIDE);
        game(&mut app).change_backup(&[1; 512]);
        choose(&mut app, "Save state");
        game(&mut app).change_backup(&[2; 512]);
        choose(&mut app, "Load state");
        assert_eq!(game(&mut app).backup(), [1; 512]);
        choose(&mut app, "Restore save");
        assert_eq!(game(&mut app).backup(), [2; 512]);
        assert!(app.playing());
        assert!(app.write_save());
        assert_eq!(save_file(&app, &rom), [2; 512]);
    }

    /// Tap one of the items after the games.
    fn choose_below(app: &mut App, item: &str) {
        app.show_library();
        tap_below(app, item);
    }
    fn tap_below(app: &mut App, item: &str) {
        let i = app.library.items.iter().position(|m| m == item).unwrap();
        app.menu_event(Event::Activate(i));
    }

    #[test]
    fn saves_move_to_a_new_phone_with_the_place() {
        let (dir, rom, mut app) = playing("export", WIDE);
        game(&mut app).change_backup(&[1; 512]);
        choose(&mut app, "Save state");
        game(&mut app).change_backup(&[7; 512]);
        (0..5).for_each(|_| game(&mut app).run_frame());
        choose_below(&mut app, "Export saves...");
        assert_eq!(app.take_requests(), [Request::KeepSaves]);
        app.draw();
        let file = dir.0.join("kept.zip");
        std::fs::copy(app.store.export_file(), &file).unwrap();
        app.picked(Picked::File(app.store.export_file()));
        assert!(app.toast.as_ref().unwrap().0.ends_with("Games: 1"));
        assert!(!app.store.export_file().exists());
        assert_eq!((app.screen, frames(&app)), (Screen::Library, 5));

        // The other phone has no game yet, and nothing to lose.
        let new = temp_store("import");
        let mut app = App::new(new.0.clone(), TALL);
        choose_below(&mut app, "Export saves...");
        assert_eq!(app.take_requests(), [], "there are none");
        choose_below(&mut app, "Import saves...");
        assert_eq!(app.take_requests(), [Request::OpenSaves]);
        app.picked(Picked::File(file.clone()));
        assert!(app.toast.as_ref().unwrap().0.ends_with("Games: 1"));
        assert!(!file.exists() && app.machine.is_none());
        let copy = new.0.join("roms/tiny.nds");
        std::fs::copy(&rom, &copy).unwrap();
        app.key(Key::South, true);
        app.picked(Picked::File(copy));
        assert_eq!((game(&mut app).backup()[0], frames(&app)), (7, 5));
        choose(&mut app, "Load state");
        assert_eq!(game(&mut app).backup(), [1; 512]);
    }

    #[test]
    fn an_import_replaces_the_running_games_save_and_keeps_it_aside() {
        let (dir, rom, mut app) = playing("replace", WIDE);
        let file = dir.0.join("import.zip");
        let mut zip = ezds::romzip::Writer::new(vec![]);
        zip.add("saves/tiny.nds.sav", &[9; 512]).unwrap();
        let zip = zip.finish().unwrap();
        game(&mut app).change_backup(&[7; 512]);
        game(&mut app).run_frame();
        // The first tap only warns, also after something else was tapped.
        assert!(app.write_save());
        choose_below(&mut app, "Import saves...");
        tap_below(&mut app, "Export saves...");
        app.picked(Picked::Cancelled);
        app.take_requests();
        tap_below(&mut app, "Import saves...");
        assert_eq!((app.take_requests(), app.screen), (vec![], Screen::Library));
        tap_below(&mut app, "Import saves...");
        assert_eq!(app.take_requests(), [Request::OpenSaves]);
        // A bad file: the game goes on where it was.
        std::fs::write(&file, b"no zip").unwrap();
        app.picked(Picked::File(file.clone()));
        assert!(app.toast.as_ref().unwrap().0.contains("not imported"));
        assert_eq!((game(&mut app).backup()[0], frames(&app)), (7, 1));
        // A good one: from the title, as the file has no place for it.
        std::fs::write(&file, zip).unwrap();
        app.asked = Asked::Import;
        app.picked(Picked::File(file));
        assert_eq!((game(&mut app).backup()[0], frames(&app)), (9, 0));
        assert!(
            !app.store.resume(&rom).exists(),
            "that was the other save's"
        );
        app.suspend();
        assert_eq!(save_file(&app, &rom), [9; 512]);
        choose(&mut app, "Restore save");
        assert_eq!(game(&mut app).backup(), [7; 512]);
    }

    #[test]
    fn a_game_is_removed_only_when_asked_twice() {
        let (dir, rom, mut app) = playing("remove", WIDE);
        game(&mut app).change_backup(&[7; 512]);
        let tap = |app: &mut App, item| {
            app.menu_item(MENU.iter().position(|&m| m == item).unwrap());
        };
        app.open_menu();
        tap(&mut app, "Remove game");
        tap(&mut app, "Sound");
        tap(&mut app, "Remove game");
        app.open_menu();
        tap(&mut app, "Remove game");
        assert!(rom.exists() && app.machine.is_some());
        tap(&mut app, "Remove game");
        assert!(!rom.exists() && app.machine.is_none());
        assert_eq!(app.screen, Screen::Library);
        assert!(app.library_roms.is_empty());
        assert_eq!(save_file(&app, &rom), [7; 512], "the saves stay");
        assert_eq!(Store::new(dir.0.clone()).load_settings().rom, None);
    }

    /// The canvas has twice the pixels of the other ez apps', whose text is 2.
    #[test]
    fn menus_are_as_large_as_in_the_other_ez_apps() {
        for canvas in [WIDE, TALL] {
            let l = Layout::new(canvas.0, canvas.1, 0, View::default());
            assert_eq!(overlay::text_scale(&l), 4);
        }
    }

    #[test]
    fn the_lid_closes_from_the_menu_and_opens_by_itself() {
        let (_dir, _, mut app) = playing("lid", WIDE);
        choose(&mut app, "Close the lid");
        assert!(app.playing());
        let mut closed = 0;
        while app.lid > 0 || closed == 0 {
            std::thread::sleep(Duration::from_millis(5));
            if app.tick() {
                assert!(game(&mut app).lid_closed());
                closed += 1;
            }
        }
        while !app.tick() {}
        assert!(!game(&mut app).lid_closed());
    }

    #[test]
    fn a_damaged_state_leaves_the_game_alone() {
        let (dir, _, mut app) = playing("damaged", WIDE);
        let mut bytes = game(&mut app).save();
        game(&mut app).poke(SPOT, 7);
        let before = game(&mut app).save();
        bytes.truncate(bytes.len() - 5);
        let file = dir.0.join("cut.state");
        std::fs::write(&file, bytes).unwrap();
        assert!(load_state(game(&mut app), &file, &dir.0.join("aside")).is_err());
        assert!(game(&mut app).save() == before);
    }

    #[test]
    fn the_menu_saves_and_loads_and_changes_the_settings() {
        let (dir, _, mut app) = playing("menu", WIDE);
        choose(&mut app, "Load state");
        assert!(app.playing() && app.toast.take().unwrap().0.contains("No saved state"));
        game(&mut app).poke(SPOT, 7);
        choose(&mut app, "Save state");
        game(&mut app).poke(SPOT, 8);
        choose(&mut app, "Load state");
        assert_eq!((game(&mut app).peek(SPOT), app.playing()), (7, true));
        for item in ["Filter", "Sound", "Wide view", "Acceleration"] {
            choose(&mut app, item);
            assert_eq!(app.screen, Screen::Menu);
        }
        let kept = Store::new(dir.0.clone()).load_settings();
        assert_eq!(
            (kept.filter, kept.sound, kept.view),
            (Filter::ALL[1], false, View::BigTouch)
        );
        // Not every computer that runs this has OpenGL.
        let failed = app.toast.as_ref().is_some_and(|t| t.0.contains("No acc"));
        assert_eq!(kept.accel, if failed { 0 } else { 2 });
        assert!(!app.sound_on());
    }

    #[test]
    fn a_drag_scrolls_a_list_and_a_tap_chooses() {
        let (_dir, _, mut app) = playing("drag", TALL);
        app.open_menu();
        app.draw();
        let y = (0..TALL.1 as i32)
            .find(|&y| app.menu.item_at(540, y) == Some(1))
            .unwrap() as f32
            + 4.0;
        down(&mut app, 0, (540.0, y));
        app.touch(Touch::Move {
            id: 0,
            x: 540.0,
            y: y - 200.0,
        });
        app.touch(Touch::Up {
            id: 0,
            x: 540.0,
            y: y - 200.0,
        });
        assert_eq!(app.screen, Screen::Menu);
        assert!(app.menu.selected > 1);
        app.open_menu();
        app.draw();
        tap(&mut app, 0, (540.0, y));
        assert!(app.toast.as_ref().unwrap().0 == "State saved" && app.playing());
    }

    #[test]
    fn the_speed_button_steps_through_the_speeds() {
        let (_dir, rom, mut app) = playing("speed", TALL);
        let f = app.layout.fast;
        let mut seen = vec![app.speed];
        for id in 0..4 {
            tap(&mut app, id, ((f.x + 4) as f32, (f.y + 4) as f32));
            seen.push(app.speed);
        }
        assert_eq!(seen, [1, 2, 4, 8, 1]);
        assert_eq!(app.input().0, 0, "the speed button is not a game button");
        // A trigger does the same; a new game starts at normal.
        app.key(Key::Speed, true);
        assert_eq!(app.speed, 2);
        app.boot(&rom, false);
        assert_eq!(app.speed, 1);
    }

    #[test]
    fn a_game_at_normal_speed_follows_the_screen() {
        let (_dir, _, mut app) = playing("screen", TALL);
        let mut at = 0;
        let mut refresh = |app: &mut App, n: u32| {
            for _ in 0..n {
                at += 16_666_667;
                app.refreshed(at);
            }
        };
        refresh(&mut app, 20);
        assert!(app.follows_screen());
        while app.tick() {} // Those that piled up.
        // One frame to a refresh, whatever the time, and none between.
        for _ in 0..30 {
            let before = frames(&app);
            refresh(&mut app, 1);
            assert!(app.tick());
            assert!(!app.tick());
            assert_eq!(frames(&app), before + 1);
        }
        // Faster than that it goes by the clock; then back.
        app.step_speed();
        refresh(&mut app, 1);
        assert!(!app.follows_screen());
        app.set_speed(1);
        refresh(&mut app, 1);
        assert!(app.follows_screen());
        // A screen that says no more does not stop the game.
        std::thread::sleep(Duration::from_millis(300));
        app.tick();
        assert!(!app.follows_screen());
        std::thread::sleep(Duration::from_millis(40));
        assert!(app.tick());
    }

    #[test]
    fn missed_frames_are_made_up_for_unless_the_phone_is_too_slow() {
        let (_dir, _, mut app) = playing("late", TALL);
        let mut at = 0;
        let mut pass = |app: &mut App, refreshes: i64| {
            at += refreshes * 16_666_667;
            app.refreshed(at);
            let before = frames(app);
            app.tick();
            frames(app) - before
        };
        for _ in 0..30 {
            pass(&mut app, 1);
        }
        // Held up for five refreshes: two frames at a time until it is even.
        let ran: Vec<u64> = [5, 1, 1, 1, 1, 1].map(|n| pass(&mut app, n)).into();
        assert_eq!(ran, [2, 2, 2, 2, 1, 1]);
        // Three refreshes to a picture, for good: no debt piles up.
        for _ in 0..40 {
            assert_eq!(pass(&mut app, 3), LATE);
        }
        assert_eq!(pass(&mut app, 1), 1);
    }

    /// Writes what the screen looks like to PPM files, for a look by eye:
    /// `EZDS_PREVIEW_ROM=game.nds EZDS_PREVIEW_OUT=dir cargo test preview -- --ignored`.
    #[test]
    #[ignore = "writes pictures for a person to look at"]
    fn preview() {
        let rom = PathBuf::from(std::env::var("EZDS_PREVIEW_ROM").unwrap());
        let out = PathBuf::from(std::env::var("EZDS_PREVIEW_OUT").unwrap());
        for (name, canvas) in [("wide", WIDE), ("tall", TALL)] {
            let dir = temp_store(name);
            let mut app = App::new(dir.0.clone(), canvas);
            app.set_top(if canvas == TALL { 90 } else { 0 });
            let mut scalers = Default::default();
            let mut ppm = |app: &mut App, tag: &str| {
                let mut fb = Framebuffer::new(1, 1);
                let fb = match app.scene() {
                    Some(scene) => {
                        let start = Instant::now();
                        scene.draw(&mut fb, &mut scalers);
                        println!("{name}-{tag} drawn in {:?}", start.elapsed());
                        &fb
                    }
                    None => app.draw(),
                };
                let mut bytes = format!("P6 {} {} 255\n", fb.width(), fb.height()).into_bytes();
                bytes.extend(
                    fb.as_u32_slice()
                        .iter()
                        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]),
                );
                std::fs::write(out.join(format!("{name}-{tag}.ppm")), bytes).unwrap();
            };
            ppm(&mut app, "empty");
            for n in 0..14 {
                std::fs::write(dir.0.join(format!("roms/Game {n}.nds")), []).unwrap();
            }
            let copy = dir.0.join("roms").join(rom.file_name().unwrap());
            std::fs::copy(&rom, &copy).unwrap();
            app.boot(&copy, false);
            for _ in 0..600 {
                game(&mut app).run_frame();
            }
            ppm(&mut app, "tips");
            app.close_tips();
            app.step_speed();
            let d = app.layout.dpad;
            down(&mut app, 1, (d.x + d.r * 0.8, d.y));
            for view in View::ALL {
                app.settings.view = view;
                app.arrange();
                app.layout.listens = game(&mut app).listens();
                ppm(&mut app, &format!("playing-{}", view.name()));
            }
            app.settings.view = View::default();
            app.arrange();
            for filter in Filter::ALL {
                app.settings.filter = filter;
                ppm(&mut app, &format!("filter-{}", filter.name()));
            }
            app.settings.filter = Filter::Nearest;
            app.toast = None;
            app.open_menu();
            ppm(&mut app, "menu");
            app.cheats =
                Cheats::from_text("02001234 00000063 Always 99 lives\n[ ] 12001234:00000001\n");
            app.show_cheats();
            ppm(&mut app, "cheats");
            choose(&mut app, "Change game");
            ppm(&mut app, "library");
            app.library.selected = app.library.items.len() - 1;
            app.importing = false;
            app.menu_event(Event::Activate(app.library.selected));
            ppm(&mut app, "saves");
        }
    }
}
