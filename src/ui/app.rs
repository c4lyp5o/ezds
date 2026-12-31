//! The windowed front end: launcher, ROM browser, the running game with a
//! status bar, and the pause menu.
//!
//! [`App`] is everything but the window: keys, mouse and pad state go in, a
//! 512x448 surface comes out, so it is tested without a display. The game's
//! two screens are in the middle of it at their own size, see [`Screens`].
//! [`run`] owns the window, the gamepads and the sound. The window shows the
//! surface enlarged, with the game's pixels replaced by the picture filter's
//! output (see [`compose`]).
use super::audio::Sound;
use super::gamepad::Gamepads;
use super::pad::{self, PadButtons};
use super::{
    config::{self, Config},
    draw::{self, color},
    widgets::{Browser, Event, Menu, Pick, UiKey},
};
use crate::accel;
use crate::cheat::{Cheats, Choice};
use crate::console::{Button, Console, LID_FRAMES};
use crate::fb::Framebuffer;
use crate::layout::{H, Screens, W};
use crate::pace::{Pacer, local_time, next_speed, speed_label};
use crate::rewind::Rewind;
use crate::video::{Filter, Scaler};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Scale, Window, WindowOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Save slots per game.
const SLOTS: usize = 4;
/// How far menus darken the game behind them.
const DIM: u32 = 110;
/// How long a message stays up.
const MESSAGE_TIME: Duration = Duration::from_secs(5);
/// How often a changed save is written while playing.
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// Window ticks to one step of the rewind: twice the game's speed.
const REWIND_TICKS: u32 = 5;
/// Even the shortest click lasts this many frames, or a game may miss it.
const TAP: u32 = 3;

fn human_age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn cap_label(cap: u32) -> String {
    match cap {
        0 => "off".into(),
        60 => "60 (real time)".into(),
        n => format!("{n} ({:.1}x)", n as f64 / crate::pace::DS_FPS),
    }
}

/// The window's size at `scale`.
fn size_label(scale: u32) -> String {
    format!("Window size: {}x{}", W * scale as usize, H * scale as usize)
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// What a launcher item does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Launch {
    Browse,
    Recent(PathBuf),
    LoadState,
    Size,
    Filter,
    Accel,
    Controls,
    Quit,
}

/// What a pause-menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause {
    Resume,
    Reset,
    Save,
    Load,
    /// Bring back the in-game save that a state replaced.
    Restore,
    Screenshot,
    Status,
    Sound,
    Speed,
    Cap,
    Size,
    Filter,
    Accel,
    Screens,
    Lid,
    Cheats,
    Controls,
    Launcher,
    Quit,
}

/// The pause menu, in order.
const PAUSE: [Pause; 19] = [
    Pause::Resume,
    Pause::Save,
    Pause::Load,
    Pause::Restore,
    Pause::Cheats,
    Pause::Screenshot,
    Pause::Speed,
    Pause::Screens,
    Pause::Lid,
    Pause::Accel,
    Pause::Filter,
    Pause::Size,
    Pause::Sound,
    Pause::Status,
    Pause::Cap,
    Pause::Controls,
    Pause::Reset,
    Pause::Launcher,
    Pause::Quit,
];

enum Screen {
    Launcher,
    Browser(Box<Browser>),
    Running,
    Paused,
    Slots { save: bool },
    Help,
    Cheats,
    TypeCheat(String),
}

/// One thing the player did in a menu.
#[derive(Clone, Copy)]
enum Input {
    Key(UiKey),
    Mouse { x: i32, y: i32, clicked: bool },
}

impl Input {
    fn menu(self, menu: &mut Menu) -> Event {
        match self {
            Input::Key(k) => menu.key(k),
            Input::Mouse { x, y, clicked } => menu.mouse(x, y, clicked),
        }
    }
    fn browser(self, browser: &mut Browser) -> Pick {
        match self {
            Input::Key(k) => browser.key(k),
            Input::Mouse { x, y, clicked } => browser.mouse(x, y, clicked),
        }
    }
}

struct App {
    screen: Screen,
    machine: Option<Console>,
    rom_path: Option<PathBuf>,
    launcher: Menu,
    launch: Vec<Launch>,
    pause: Menu,
    slots: Menu,
    cheats: Cheats,
    cheat_menu: Menu,
    /// Where the browser starts.
    directory: PathBuf,
    cfg: Config,
    /// Where settings, saves, states, screenshots and cheat lists go.
    home: PathBuf,
    message: String,
    message_at: Instant,
    quit: bool,
    rewind: Rewind,
    /// Reused sample buffer for the audio of the last [`App::emulate`].
    sample_buf: Vec<i16>,
    /// Holds emulation to the frame-rate cap times the speed.
    pacer: Pacer,
    /// Speed multiplier chosen with F or the pause menu: 1, 2, 4 or 8.
    boost: u32,
    /// Tab and R (or the triggers) on the last tick.
    fast: bool,
    rewinding: bool,
    /// Ticks of this rewind.
    rewind_ticks: u32,
    /// The stylus: where it is, the frames that saw it, and whether the mouse
    /// button is still down.
    pen: Option<(u8, u8)>,
    pen_frames: u32,
    pen_down: bool,
    /// Frames until the lid opens again.
    lid: u64,
    /// When the game's save was last looked at.
    saved_at: Instant,
    /// Frames per second for the status bar, and its count so far.
    rate: f64,
    rate_at: Instant,
    rate_frames: u64,
}
impl App {
    #[cfg(test)]
    fn new(home: PathBuf) -> Self {
        Self::with_config(home.clone(), Config::default(), home)
    }
    fn with_config(directory: PathBuf, cfg: Config, home: PathBuf) -> Self {
        let now = Instant::now();
        let mut app = Self {
            screen: Screen::Launcher,
            machine: None,
            rom_path: None,
            launcher: Menu::new("Start", Vec::new()),
            launch: Vec::new(),
            pause: Menu::new("Paused", Vec::new()),
            slots: Menu::new("Save state", Vec::new()),
            cheats: Cheats::default(),
            cheat_menu: Menu::new("Cheats", Vec::new()),
            directory,
            home,
            message: String::new(),
            message_at: now,
            quit: false,
            rewind: Rewind::new(),
            sample_buf: Vec::new(),
            pacer: Pacer::new(cfg.fps()),
            boost: 1,
            fast: false,
            rewinding: false,
            rewind_ticks: 0,
            pen: None,
            pen_frames: 0,
            pen_down: false,
            lid: 0,
            saved_at: now,
            rate: 0.0,
            rate_at: now,
            rate_frames: 0,
            cfg,
        };
        app.pause.min_width = draw::text_width("Window size: 2048x1792", 2);
        app.refresh_launcher();
        app.refresh_pause();
        app
    }
    fn say(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_at = Instant::now();
    }
    /// Rebuild the launcher: the last game, browse, the games before it, settings.
    fn refresh_launcher(&mut self) {
        let mut items = Vec::new();
        let mut recent = self.cfg.recent.iter();
        match recent.next() {
            Some(last) => {
                items.push((
                    format!("Play {}", name_of(last)),
                    Launch::Recent(last.clone()),
                ));
                items.push(("Browse for a game...".into(), Launch::Browse));
            }
            None => items.push(("Choose a game...".into(), Launch::Browse)),
        }
        items.extend(recent.map(|p| (format!("  {}", name_of(p)), Launch::Recent(p.clone()))));
        if !self.cfg.recent.is_empty() {
            items.push(("Load state...".into(), Launch::LoadState));
        }
        items.extend([
            (size_label(self.cfg.scale), Launch::Size),
            (
                format!("Filter: {}", self.cfg.filter.label()),
                Launch::Filter,
            ),
            (accel::label(self.cfg.accel), Launch::Accel),
            ("Controls".into(), Launch::Controls),
            ("Quit".into(), Launch::Quit),
        ]);
        let (labels, actions) = items.into_iter().unzip();
        self.launcher.set_items(labels);
        self.launch = actions;
    }
    fn refresh_pause(&mut self) {
        let labels = PAUSE
            .iter()
            .map(|item| match item {
                Pause::Resume => "Resume".into(),
                Pause::Reset => "Reset game".into(),
                Pause::Save => "Save state...".into(),
                Pause::Load => "Load state...".into(),
                Pause::Restore => "Restore save".into(),
                Pause::Screenshot => "Screenshot".into(),
                Pause::Status => format!("Status bar: {}", on_off(self.cfg.status)),
                Pause::Sound => format!("Sound: {}", on_off(self.cfg.sound)),
                Pause::Speed => format!("Speed: {}", speed_label(self.boost)),
                Pause::Cap => format!("FPS cap: {}", cap_label(self.cfg.fps_cap)),
                Pause::Size => size_label(self.cfg.scale),
                Pause::Filter => format!("Filter: {}", self.cfg.filter.label()),
                Pause::Accel => accel::label(self.cfg.accel),
                Pause::Screens => format!("Screens: {}", self.cfg.screens.label()),
                Pause::Lid => "Close the lid".into(),
                Pause::Cheats => "Cheats...".into(),
                Pause::Controls => "Controls".into(),
                Pause::Launcher => "Return to launcher".into(),
                Pause::Quit => "Quit".into(),
            })
            .collect();
        self.pause.set_items(labels);
    }
    fn persist(&self) -> Result<(), String> {
        let path = self.home.join("ui.conf");
        self.cfg
            .save_to(&path)
            .map_err(|e| format!("{}: {e}", path.display()))
    }
    /// A setting changed: save it and show it in the menus.
    fn changed(&mut self) {
        if let Err(e) = self.persist() {
            self.say(format!("Settings not saved: {e}"));
        }
        self.refresh_launcher();
        self.refresh_pause();
    }
    fn next_size(&mut self) {
        // 8 is accepted from the settings file, but no screen shows it.
        self.cfg.scale = match self.cfg.scale {
            1 => 2,
            2 => 4,
            _ => 1,
        };
        self.changed();
    }
    fn next_filter(&mut self) {
        self.cfg.filter = self.cfg.filter.next();
        self.changed();
    }
    fn next_accel(&mut self) {
        self.cfg.accel = accel::next(self.cfg.accel);
        self.say(accel::label(self.cfg.accel));
        self.accelerate();
        self.changed();
    }
    /// Use the setting for the game that is running.
    fn accelerate(&mut self) {
        if let Some(m) = &mut self.machine
            && let Err(e) = m.accelerate(self.cfg.accel)
        {
            self.cfg.accel = 0;
            self.say(format!("No acceleration: {e}"));
        }
    }
    fn next_screens(&mut self) {
        self.cfg.screens = self.cfg.screens.next();
        self.changed();
    }
    /// Run at `boost` times the frame-rate cap (no cap stays no cap).
    fn set_boost(&mut self, boost: u32) {
        self.boost = boost;
        self.pacer.set_fps(self.cfg.fps() * boost as f64);
        self.refresh_pause();
    }
    /// Start the game at `path`. On failure the one running goes on.
    fn load(&mut self, path: &Path) -> Result<(), String> {
        let mut machine = Console::from_rom(crate::romzip::read(path)?)?;
        self.leave_game()?;
        // A save or list that cannot be read must not be replaced by an empty one.
        machine.set_clock(local_time());
        machine.read_backup(&file_for(&self.home, "saves", path, ".sav"))?;
        let file = file_for(&self.home, "cheats", path, ".cheats");
        let list = match std::fs::read(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            r => r.map_err(|e| format!("{}: {e}", file.display()))?,
        };
        self.cheats = Cheats::from_text(&String::from_utf8_lossy(&list));
        machine.set_cheats(self.cheats.codes());
        self.rewind.clear();
        self.pen = None;
        self.lid = 0;
        self.machine = Some(machine);
        self.rom_path = Some(path.to_path_buf());
        // Every game starts at normal speed.
        self.set_boost(1);
        // Store absolute paths so the list and the browser still find them
        // if the next launch starts in another directory.
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.cfg.remember(&abs);
        if let Some(dir) = abs.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.directory = dir.to_path_buf();
            self.cfg.last_dir = Some(dir.to_path_buf());
        }
        self.launcher.selected = 0;
        self.message.clear();
        self.accelerate();
        self.screen = Screen::Running;
        self.changed();
        Ok(())
    }
    /// Write the game's own save if it changed since it was last on the disk.
    fn write_save(&mut self) -> Result<(), String> {
        self.saved_at = Instant::now();
        match (&mut self.machine, &self.rom_path) {
            (Some(m), Some(path)) => m.write_backup(&file_for(&self.home, "saves", path, ".sav")),
            _ => Ok(()),
        }
    }
    /// The game is about to end: write what it must keep.
    fn leave_game(&mut self) -> Result<(), String> {
        self.write_save()
    }
    fn show_cheats(&mut self) {
        self.cheat_menu.title = self.cheats.title().into();
        self.cheat_menu.set_items(self.cheats.items());
        self.screen = Screen::Cheats;
    }
    /// The list changed: use it, keep it and show it.
    fn cheats_changed(&mut self) {
        self.message.clear(); // "Not a code" has been put right.
        if let (Some(m), Some(path)) = (&mut self.machine, &self.rom_path) {
            m.set_cheats(self.cheats.codes());
            if let Err(e) = write(
                &file_for(&self.home, "cheats", path, ".cheats"),
                self.cheats.to_text().as_bytes(),
            ) {
                self.say(format!("Cheats not saved: {e}"));
            }
        }
        self.show_cheats();
    }
    /// A letter typed while a new cheat is asked for.
    fn typed(&mut self, c: char) {
        if let Screen::TypeCheat(text) = &mut self.screen
            && text.len() < 4000
        {
            text.push(c);
        }
    }
    fn slot_path(&self, slot: usize) -> Option<PathBuf> {
        let path = self.rom_path.as_ref()?;
        Some(file_for(
            &self.home,
            "states",
            path,
            &format!(".{slot}.state"),
        ))
    }

    /// Fill the slot menu with each slot's age (or "empty") and show it.
    fn refresh_slots(&mut self, save: bool) {
        self.slots.title = if save { "Save state" } else { "Load state" }.into();
        let items = (1..=SLOTS)
            .map(|s| {
                match self
                    .slot_path(s)
                    .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
                {
                    Some(t) => {
                        let age = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
                        format!("Slot {s}   saved {} ago", human_age(age))
                    }
                    None => format!("Slot {s}   (empty)"),
                }
            })
            .collect();
        self.slots.set_items(items);
        self.screen = Screen::Slots { save };
    }

    /// Where the in-game save goes that a state replaces.
    fn replaced_save(&self) -> Option<PathBuf> {
        let rom = self.rom_path.as_ref()?;
        Some(file_for(&self.home, "saves", rom, ".sav.replaced"))
    }

    fn restore_save(&mut self) {
        let aside = self.replaced_save();
        if let (Some(m), Some(aside)) = (&mut self.machine, aside) {
            match m.swap_backup(&aside) {
                Ok(()) => {
                    self.rewind.clear();
                    self.resume();
                    self.say("The other save is back. Game reset");
                }
                Err(e) => self.say(e),
            }
        }
    }

    fn save_slot(&mut self, slot: usize) -> Result<(), String> {
        let m = self.machine.as_ref().ok_or("no game loaded")?;
        let path = self.slot_path(slot).ok_or("no ROM path")?;
        write(&path, &m.save())
    }

    fn load_slot(&mut self, slot: usize) -> Result<(), String> {
        let path = self.slot_path(slot).ok_or("no ROM path")?;
        let data = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("Slot {slot} is empty"));
            }
            r => r.map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let aside = self.replaced_save().ok_or("no ROM path")?;
        let m = self.machine.as_mut().ok_or("no game loaded")?;
        m.load_keeping(&data, &aside)?;
        m.set_clock(local_time());
        self.rewind.clear();
        Ok(())
    }

    /// Save or load a slot and say how it went; true when it worked.
    fn use_slot(&mut self, save: bool, slot: usize) -> bool {
        let r = if save {
            self.save_slot(slot)
        } else {
            self.load_slot(slot)
        };
        let ok = r.is_ok();
        self.say(match r {
            Ok(()) => format!("{} slot {slot}", if save { "Saved" } else { "Loaded" }),
            Err(e) => e,
        });
        ok
    }

    fn screenshot(&mut self) {
        let r = (|| {
            let m = self.machine.as_ref().ok_or("no game loaded")?;
            let rom = self.rom_path.as_ref().ok_or("no ROM path")?;
            // The first number not taken yet.
            let file = (0u64..)
                .map(|i| file_for(&self.home, "screens", rom, &format!("-{i}.png")))
                .find(|f| !f.exists())
                .ok_or("too many screenshots")?;
            std::fs::create_dir_all(self.home.join("screens"))
                .map_err(|e| format!("screens: {e}"))?;
            m.frame().shown().write_png(&file, 1)?;
            Ok::<_, String>(format!("Screenshot: {}", file.display()))
        })();
        self.say(r.unwrap_or_else(|e| format!("Screenshot failed: {e}")));
    }

    /// Start a game from the launcher; one that vanished or broke is dropped
    /// from the list.
    fn launch_recent(&mut self, path: &Path) -> bool {
        let Err(e) = self.load(path) else { return true };
        self.cfg.recent.retain(|r| r != path);
        self.changed();
        self.say(e);
        self.screen = Screen::Launcher;
        false
    }

    fn key(&mut self, key: UiKey) {
        self.input(Input::Key(key));
    }

    fn input(&mut self, input: Input) {
        let screen = std::mem::replace(&mut self.screen, Screen::Launcher);
        match screen {
            Screen::Launcher => {
                if let Event::Activate(i) = input.menu(&mut self.launcher) {
                    match self.launch.get(i).cloned() {
                        Some(Launch::Browse) => {
                            let browser =
                                Browser::new("Choose a game (.nds or .zip)", &self.directory);
                            self.screen = Screen::Browser(Box::new(browser.only(&["nds", "zip"])));
                        }
                        Some(Launch::Recent(path)) => {
                            self.launch_recent(&path);
                        }
                        Some(Launch::LoadState) => {
                            if let Some(path) = self.cfg.recent.first().cloned()
                                && self.launch_recent(&path)
                            {
                                self.refresh_slots(false);
                            }
                        }
                        Some(Launch::Size) => self.next_size(),
                        Some(Launch::Filter) => self.next_filter(),
                        Some(Launch::Accel) => self.next_accel(),
                        Some(Launch::Controls) => self.screen = Screen::Help,
                        Some(Launch::Quit) | None => self.quit = true,
                    }
                }
            }
            Screen::Browser(mut browser) => {
                let ev = input.browser(&mut browser);
                let dir = browser.dir.clone();
                // Navigating is remembered in memory as you go; it is written
                // when you leave the browser (or the window) so that a long
                // browse is one write, not one per key.
                self.directory = dir.clone();
                self.cfg.last_dir = Some(dir);
                match ev {
                    Pick::File(path) => {
                        if let Err(e) = self.load(&path) {
                            self.say(e);
                            // Stay in the folder so another file can be picked.
                            self.screen = Screen::Browser(browser);
                            if let Err(e) = self.persist() {
                                self.say(format!("Settings not saved: {e}"));
                            }
                        }
                    }
                    Pick::Cancel => {
                        if let Err(e) = self.persist() {
                            self.say(format!("Settings not saved: {e}"));
                        }
                        self.screen = Screen::Launcher;
                    }
                    Pick::None => self.screen = Screen::Browser(browser),
                }
            }
            Screen::Running => {
                self.screen = Screen::Running;
                if let Input::Key(UiKey::Escape) = input {
                    self.pause.selected = 0;
                    self.screen = Screen::Paused;
                }
            }
            Screen::Paused => {
                self.screen = Screen::Paused;
                match input.menu(&mut self.pause) {
                    Event::Cancel => self.resume(),
                    Event::Activate(i) => {
                        if let Some(&item) = PAUSE.get(i) {
                            self.pause_item(item)
                        }
                    }
                    Event::None => {}
                }
            }
            Screen::Slots { save } => match input.menu(&mut self.slots) {
                Event::Activate(i) => {
                    if self.use_slot(save, i + 1) && !save {
                        self.resume();
                    } else {
                        self.refresh_slots(save);
                    }
                }
                Event::Cancel => self.screen = Screen::Paused,
                Event::None => self.screen = Screen::Slots { save },
            },
            Screen::Cheats => match input.menu(&mut self.cheat_menu) {
                Event::Activate(i) => match self.cheats.choose(i) {
                    Choice::Changed => self.cheats_changed(),
                    Choice::Add => self.screen = Screen::TypeCheat(String::new()),
                    Choice::Nothing => self.show_cheats(),
                },
                Event::Cancel => {
                    if self.cheats.back() {
                        self.show_cheats()
                    } else {
                        self.screen = Screen::Paused
                    }
                }
                Event::None => self.screen = Screen::Cheats,
            },
            Screen::TypeCheat(mut text) => match input {
                Input::Key(UiKey::Escape) => self.show_cheats(),
                Input::Key(UiKey::Enter) => match self.cheats.add_line(&text) {
                    Ok(()) => self.cheats_changed(),
                    Err(e) => {
                        self.say(e);
                        self.screen = Screen::TypeCheat(text);
                    }
                },
                Input::Key(UiKey::Back) => {
                    text.pop();
                    self.screen = Screen::TypeCheat(text);
                }
                _ => self.screen = Screen::TypeCheat(text),
            },
            Screen::Help => {
                let close = matches!(input, Input::Key(_) | Input::Mouse { clicked: true, .. });
                self.screen = match (close, self.machine.is_some()) {
                    (false, _) => Screen::Help,
                    (true, true) => Screen::Paused,
                    (true, false) => Screen::Launcher,
                };
            }
        }
    }

    fn resume(&mut self) {
        self.pacer.reset();
        if let Some(m) = &mut self.machine {
            m.set_clock(local_time());
        }
        self.screen = Screen::Running;
    }

    fn pause_item(&mut self, item: Pause) {
        match item {
            Pause::Resume => self.resume(),
            Pause::Reset => {
                self.rewind.clear();
                if let Some(m) = &mut self.machine
                    && let Err(e) = m.reset()
                {
                    self.say(e);
                }
                self.resume();
            }
            Pause::Save => self.refresh_slots(true),
            Pause::Load => self.refresh_slots(false),
            Pause::Restore => self.restore_save(),
            Pause::Screenshot => self.screenshot(),
            Pause::Status => {
                self.cfg.status = !self.cfg.status;
                self.changed();
            }
            Pause::Sound => {
                self.cfg.sound = !self.cfg.sound;
                self.changed();
            }
            Pause::Speed => self.set_boost(next_speed(self.boost)),
            Pause::Cap => {
                self.cfg.fps_cap = self.cfg.next_fps_cap();
                self.set_boost(self.boost);
                self.changed();
            }
            Pause::Size => self.next_size(),
            Pause::Filter => self.next_filter(),
            Pause::Accel => self.next_accel(),
            Pause::Screens => self.next_screens(),
            Pause::Lid => {
                self.lid = LID_FRAMES;
                self.say("The lid is closed for a moment");
                self.resume();
            }
            Pause::Cheats => {
                self.cheats.open();
                self.cheat_menu.selected = 0;
                self.show_cheats();
            }
            Pause::Controls => self.screen = Screen::Help,
            Pause::Launcher => match self.leave_game() {
                Ok(()) => {
                    self.rewind.clear();
                    self.machine = None;
                    self.rom_path = None;
                    self.screen = Screen::Launcher;
                }
                Err(e) => self.say(e),
            },
            Pause::Quit => match self.leave_game() {
                Ok(()) => self.quit = true,
                Err(e) => self.say(e),
            },
        }
    }

    /// A front-end key pressed while the game runs.
    fn hotkey(&mut self, key: Key) {
        match key {
            Key::Escape | Key::P => self.key(UiKey::Escape),
            Key::F5 => {
                self.use_slot(true, 1);
            }
            Key::F9 => {
                self.use_slot(false, 1);
            }
            Key::F12 => self.screenshot(),
            Key::F2 => {
                self.next_filter();
                self.say(format!("Filter: {}", self.cfg.filter.label()));
            }
            Key::F3 => {
                self.next_screens();
                self.say(format!("Screens: {}", self.cfg.screens.label()));
            }
            Key::F4 => self.next_accel(),
            Key::F => {
                self.set_boost(next_speed(self.boost));
                let sound = if self.boost > 1 { " (sound off)" } else { "" };
                self.say(format!("Speed: {}{sound}", speed_label(self.boost)));
            }
            _ => {}
        }
    }

    /// The mouse over the running game, at (x, y) of the surface. The stylus
    /// goes down with a click on the touch screen and then stays on it.
    fn stylus(&mut self, at: Option<(i32, i32)>, clicked: bool, down: bool) {
        let screens = self.cfg.screens;
        if clicked && let Some(point) = at.and_then(|(x, y)| screens.touch(x, y)) {
            self.pen = Some(point);
            self.pen_frames = 0;
            self.pen_down = true;
        }
        self.pen_down &= down;
        if self.pen_down
            && let Some((x, y)) = at
        {
            self.pen = Some(screens.nearest(x, y));
        }
    }

    /// Run one frame with the buttons in `pad` held.
    fn step(&mut self, pad: u16) {
        if !self.pen_down && self.pen_frames >= TAP {
            self.pen = None;
        }
        self.pen_frames = self.pen_frames.saturating_add(1);
        let Some(m) = &mut self.machine else {
            return;
        };
        self.rewind.record(m);
        let lid = if self.lid > 0 { Button::LID } else { 0 };
        self.lid = self.lid.saturating_sub(1);
        m.set_pad(pad | lid);
        m.set_touch(self.pen);
        m.run_frame();
        m.drain_into(&mut self.sample_buf);
        // Sped up or slowed down, the game keeps the right time.
        if m.frame().number.is_multiple_of(60) {
            m.set_clock(local_time());
        }
    }

    /// One window tick: the frames that are due, within `budget`. `fast` runs
    /// flat out for the whole budget; `rewind` goes back in steps, and wins
    /// when both are held. The sound is in [`App::samples`] afterwards.
    fn emulate(&mut self, pad: u16, fast: bool, rewind: bool, budget: Duration) {
        self.sample_buf.clear();
        let fast = fast && !rewind;
        if (self.fast && !fast) || (self.rewinding && !rewind) {
            // The skipped time is neither owed nor owing.
            self.pacer.reset();
            self.rewind_ticks = 0;
        }
        (self.fast, self.rewinding) = (fast, rewind);
        // Sped-up sound would only pile up behind the picture: make none.
        let audible = self.audible();
        if let Some(m) = &mut self.machine {
            m.set_capture(audible);
        }
        let started = Instant::now();
        let mut ran = 0;
        if rewind {
            if self.rewind_ticks.is_multiple_of(REWIND_TICKS)
                && let Some(m) = &mut self.machine
            {
                self.rewind.step_back(m);
            }
            self.rewind_ticks += 1;
        } else {
            let due = if fast { u64::MAX } else { self.pacer.due() };
            while ran < due && (ran == 0 || started.elapsed() < budget) {
                self.step(pad);
                ran += 1;
            }
            if !fast {
                self.pacer.ran(ran);
            }
        }
        if !audible {
            self.sample_buf.clear();
        }
        if self.saved_at.elapsed() >= SAVE_EVERY
            && let Err(e) = self.write_save()
        {
            self.say(format!("Game save not written: {e}"));
        }
        self.rate_frames += ran;
        let elapsed = self.rate_at.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            self.rate = self.rate_frames as f64 / elapsed;
            self.rate_at = Instant::now();
            self.rate_frames = 0;
        }
    }

    /// The game is at its own speed, and sound is wanted.
    fn audible(&self) -> bool {
        self.cfg.sound && !self.fast && !self.rewinding && self.boost == 1
    }

    /// The sound of the last [`App::emulate`] call (interleaved left, right).
    fn samples(&self) -> &[i16] {
        &self.sample_buf
    }

    /// The game is on the screen: `Some(dimmed)`.
    fn shows_game(&self) -> Option<bool> {
        self.machine.as_ref()?;
        match self.screen {
            Screen::Running => Some(false),
            Screen::Paused
            | Screen::Slots { .. }
            | Screen::Help
            | Screen::Cheats
            | Screen::TypeCheat(_) => Some(true),
            Screen::Launcher | Screen::Browser(_) => None,
        }
    }

    fn draw(&mut self, fb: &mut Framebuffer) {
        let game = self.shows_game();
        fb.clear(color::BG);
        if let (Some(_), Some(m)) = (game, &self.machine) {
            self.cfg.screens.paint(fb, &m.frame().pixels);
        }
        if game == Some(true) {
            draw::shade(fb, 0, 0, W, H, color::BG, DIM);
        }
        match &mut self.screen {
            Screen::Launcher => self.draw_launcher(fb),
            Screen::Browser(b) => b.draw(fb, 2),
            Screen::Paused => self.pause.draw(fb, PAUSE.len(), 2, true),
            Screen::Slots { .. } => self.slots.draw(fb, SLOTS, 2, true),
            Screen::Cheats => self.cheat_menu.draw(fb, 14, 2, true),
            Screen::TypeCheat(text) => draw_typing(fb, text),
            Screen::Help => draw_help(fb),
            Screen::Running => {
                if self.cfg.status {
                    self.draw_status(fb)
                }
            }
        }
        if !self.message.is_empty() && self.message_at.elapsed() < MESSAGE_TIME {
            let msg = draw::ellipsize(&self.message, W - 24, 1);
            let w = draw::text_width(&msg, 1) + 16;
            let x = ((W - w) / 2) as i32;
            draw::panel(fb, x, 8, w, draw::line_height(1) + 8, true);
            draw::text(fb, x + 8, 13, &msg, color::WARN, 1);
        }
    }

    fn draw_launcher(&mut self, fb: &mut Framebuffer) {
        let centred = |fb: &mut Framebuffer, y: i32, text: &str, rgb, scale| {
            let x = (W as i32 - draw::text_width(text, scale) as i32) / 2;
            draw::text(fb, x, y, text, rgb, scale);
        };
        centred(fb, 34, "ezds", color::ACCENT, 6);
        centred(
            fb,
            88,
            "a Nintendo DS emulator, written from scratch",
            color::DIM,
            1,
        );
        self.launcher.draw(fb, 10, 2, false);
        if self.cfg.recent.is_empty() {
            centred(
                fb,
                H as i32 - 36,
                "New here? Choose a .nds or .zip game. Controls lists every key.",
                color::TEXT,
                1,
            );
        }
        centred(
            fb,
            H as i32 - 20,
            "Up/Down select   Enter choose   mouse works too",
            color::DIM,
            1,
        );
    }

    fn draw_status(&self, fb: &mut Framebuffer) {
        let Some(m) = &self.machine else { return };
        let line = draw::line_height(1);
        let y = (H - line - 2) as i32;
        draw::shade(fb, 0, y - 2, W, line + 4, color::BG, 200);
        let mode = if self.rewinding {
            format!("<< rewind, {:.0} s left", self.rewind.seconds())
        } else if self.fast {
            ">> fast-forward".into()
        } else if self.boost > 1 {
            format!(">> speed x{}", self.boost)
        } else {
            format!("cap {}", cap_label(self.cfg.fps_cap))
        };
        let text = format!(
            "{} frames   {:.1} fps   {mode}   Esc: menu",
            m.frame().number,
            self.rate
        );
        draw::text(fb, 6, y, &text, color::TEXT, 1);
    }

    /// "Game - ezds 1.0.0" while one is loaded.
    fn title(&self) -> String {
        let app = format!("ezds {}", env!("CARGO_PKG_VERSION"));
        match self.rom_path.as_ref().and_then(|p| p.file_stem()) {
            Some(game) => format!("{} - {app}", game.to_string_lossy()),
            None => app,
        }
    }
}

/// The line being typed, and what to type.
fn draw_typing(fb: &mut Framebuffer, text: &str) {
    // Keep the end in sight: that is where the next letter goes.
    let from = text.len().saturating_sub(38);
    let lines = [
        format!("{}_", &text[from..]),
        String::new(),
        "Type a code, then a name if you like:".into(),
        "02001234 00000063 Infinite lives".into(),
        String::new(),
        "Enter: add    Esc: cancel".into(),
    ];
    let mut menu = Menu::new("Add a code", lines.to_vec());
    menu.highlight = false;
    menu.min_width = draw::text_width("Type a code, then a name if you like:", 2);
    menu.draw(fb, 6, 2, true);
}

fn draw_help(fb: &mut Framebuffer) {
    let lines: Vec<String> = pad::KEYS
        .iter()
        .map(|&(_, label)| label)
        .chain([""])
        .chain(pad::HOTKEYS.iter().copied())
        .map(String::from)
        .collect();
    let rows = lines.len();
    let mut menu = Menu::new("Controls (any key closes)", lines);
    menu.highlight = false;
    menu.draw(fb, rows, 2, true);
}

/// The game as the surface shows it.
struct Shown<'a> {
    /// The top screen's pixels, then the touch screen's.
    pixels: &'a [u32],
    screens: Screens,
    dim: bool,
}

/// Build the window image, `r` times the size of the UI surface `fb`
/// (512x448). Each surface pixel becomes an `r`x`r` block, except where it
/// still shows the game exactly as [`App::draw`] put it there (darkened when
/// it is dimmed): there the block comes from `hi`, the game's screens filtered
/// `k` times their size. Menus, text and the status bar keep their crisp
/// pixels.
fn compose(
    fb: &[u32],
    game: Option<Shown>,
    hi: Option<([&[u32]; 2], usize)>,
    r: usize,
    out: &mut Vec<u32>,
) {
    let ow = W * r;
    out.resize(ow * H * r, 0);
    // Every pixel enlarged as it is.
    for (line, block) in fb
        .as_chunks::<W>()
        .0
        .iter()
        .zip(out.chunks_exact_mut(ow * r))
    {
        let (first, rest) = block.split_at_mut(ow);
        for (&p, cells) in line.iter().zip(first.chunks_exact_mut(r)) {
            cells.fill(p);
        }
        for row in rest.chunks_exact_mut(ow) {
            row.copy_from_slice(first);
        }
    }
    let (Some(game), Some((hi, k))) = (game, hi) else {
        return;
    };
    let mix = |p: u32| {
        if game.dim {
            draw::mix(p, color::BG, DIM)
        } else {
            p
        }
    };
    let hw = 256 * k;
    let columns: Vec<usize> = (0..256 * r).map(|x| x * k / r).collect();
    for ((pixels, hi), (left, top)) in game
        .pixels
        .as_chunks::<{ 256 * 192 }>()
        .0
        .iter()
        .zip(hi)
        .zip(game.screens.corners())
    {
        for (y, source) in pixels.as_chunks::<256>().0.iter().enumerate() {
            let shown = &fb[(top + y) * W + left..][..256];
            for dy in 0..r {
                let filtered = &hi[(y * r + dy) * k / r * hw..][..hw];
                let row = &mut out[((top + y) * r + dy) * ow + left * r..][..256 * r];
                for (x, (cells, new)) in row
                    .chunks_exact_mut(r)
                    .zip(columns.chunks_exact(r))
                    .enumerate()
                {
                    if shown[x] == mix(source[x]) {
                        for (c, &at) in cells.iter_mut().zip(new) {
                            *c = mix(filtered[at]);
                        }
                    }
                }
            }
        }
    }
}

/// The file of one kind kept for the game at `rom`, named after its whole
/// file name.
fn file_for(home: &Path, dir: &str, rom: &Path, suffix: &str) -> PathBuf {
    let mut name = rom.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    home.join(dir).join(name)
}
fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    config::write_file(path, data).map_err(|e| format!("{}: {e}", path.display()))
}
fn ui_key(key: Key) -> Option<UiKey> {
    Some(match key {
        Key::Up => UiKey::Up,
        Key::Down => UiKey::Down,
        Key::PageUp => UiKey::PageUp,
        Key::PageDown => UiKey::PageDown,
        Key::Home => UiKey::Home,
        Key::End => UiKey::End,
        Key::Enter | Key::NumPadEnter => UiKey::Enter,
        Key::Backspace => UiKey::Back,
        Key::Escape => UiKey::Escape,
        _ => return None,
    })
}

/// The letter on a key, for typing a cheat.
fn letter(key: Key, shift: bool) -> Option<char> {
    match key {
        Key::Space => return Some(' '),
        Key::Minus | Key::NumPadMinus => return Some('-'),
        Key::Equal | Key::NumPadPlus => return Some('+'),
        Key::Semicolon => return Some(':'),
        _ => {}
    }
    // Their names: "A", "Key0", "NumPad0".
    let name = format!("{key:?}");
    let name = name.trim_start_matches("NumPad").trim_start_matches("Key");
    let c = name
        .chars()
        .next()
        .filter(|c| name.len() == 1 && c.is_ascii_alphanumeric())?;
    Some(if shift { c } else { c.to_ascii_lowercase() })
}

/// The buttons held on the keyboard.
fn keyboard_pad(win: &Window) -> u16 {
    [
        (Key::Z, Button::B),
        (Key::A, Button::A),
        (Key::X, Button::Y),
        (Key::S, Button::X),
        (Key::Q, Button::L),
        (Key::W, Button::R),
        (Key::Enter, Button::START),
        (Key::RightShift, Button::SELECT),
        (Key::Backspace, Button::SELECT),
        (Key::Up, Button::UP),
        (Key::Down, Button::DOWN),
        (Key::Left, Button::LEFT),
        (Key::Right, Button::RIGHT),
        (Key::B, Button::BLOW),
    ]
    .iter()
    .filter(|(k, _)| win.is_key_down(*k))
    .fold(0, |pad, (_, bit)| pad | bit)
}

/// How many window pixels each surface pixel gets before minifb's own
/// scaling, which only doubles the largest size.
fn render_factor(scale: u32) -> usize {
    scale.clamp(1, 4) as usize
}

fn open_window(scale: u32, title: &str) -> Result<Window, String> {
    let r = render_factor(scale);
    let scale = match scale as usize / r {
        2 => Scale::X2,
        4 => Scale::X4,
        _ => Scale::X1,
    };
    let options = WindowOptions {
        resize: true,
        scale,
        ..WindowOptions::default()
    };
    let mut win = Window::new(title, W * r, H * r, options)
        .map_err(|e| format!("cannot open window: {e}"))?;
    win.set_target_fps(60);
    Ok(win)
}

/// The mouse, turned into menu input: moving selects, a click chooses.
#[derive(Default)]
struct Mouse {
    down: bool,
    clicked: bool,
    last: Option<(i32, i32)>,
}

impl Mouse {
    fn poll(&mut self, win: &Window, r: usize) -> Option<Input> {
        let down = win.get_mouse_down(MouseButton::Left);
        let clicked = down && !self.down;
        (self.down, self.clicked) = (down, clicked);
        let (x, y) = win
            .get_mouse_pos(MouseMode::Discard)
            .map(|(x, y)| ((x / r as f32) as i32, (y / r as f32) as i32))?;
        // A pointer that just lies there must not fight the keyboard.
        let moved = self.last.is_some_and(|last| last != (x, y));
        self.last = Some((x, y));
        (moved || clicked).then_some(Input::Mouse { x, y, clicked })
    }
}

/// Show the surface, through the picture filter where it shows the game.
#[derive(Default)]
struct Presenter {
    scalers: [Scaler; 2],
    out: Vec<u32>,
}

impl Presenter {
    fn image<'a>(&'a mut self, app: &App, fb: &'a Framebuffer, r: usize) -> &'a [u32] {
        let game = app
            .shows_game()
            .zip(app.machine.as_ref())
            .map(|(dim, m)| Shown {
                pixels: &m.frame().pixels,
                screens: app.cfg.screens,
                dim,
            });
        // As large as the filter can keep up with; a whole part of `r` if
        // there is one.
        let filter = app.cfg.filter;
        let k = match r.min(filter.most()) {
            3 if r == 4 => 2,
            k => k,
        };
        // What is finer than the console's picture is shown as it is.
        let finer = game
            .as_ref()
            .and(app.machine.as_ref())
            .map(|m| m.frame().finest())
            .filter(|&(_, k)| k > 1);
        if r == 1 && finer.is_none() {
            // Too small for the filters to do anything.
            return fb.as_u32_slice();
        }
        let hi = if let Some((pixels, k)) = finer {
            // Several dots to a pixel of the window: their average.
            let most = r.next_power_of_two().min(k);
            let pixels = if most < k {
                self.scalers[0].shrink(pixels, 256 * k, k / most)
            } else {
                pixels
            };
            let (top, touch) = pixels.split_at(pixels.len() / 2);
            Some(([top, touch], most))
        } else {
            game.as_ref()
                .filter(|_| filter != Filter::Nearest)
                .map(|game| {
                    let (top, touch) = game.pixels.split_at(256 * 192);
                    let [a, b] = &mut self.scalers;
                    let screens = [(a, top), (b, touch)].map(|(scaler, pixels)| {
                        scaler.filter = filter;
                        scaler.run(pixels, 256, 192, k)
                    });
                    (screens, k)
                })
        };
        compose(fb.as_u32_slice(), game, hi, r, &mut self.out);
        &self.out
    }
}

/// Run the launcher, optionally starting a ROM directly.
/// Settings come from `ui.conf` in [`config::dir`]; with no usable last
/// directory the browser starts in the current directory.
pub fn run(rom: Option<PathBuf>) -> Result<(), String> {
    let cfg = Config::load();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let directory = cfg.last_dir.clone().filter(|d| d.is_dir()).unwrap_or(cwd);
    let mut app = App::with_config(directory, cfg, config::dir());
    if !app.cfg.read_ok() {
        app.say("Settings file unreadable; changes will not be saved");
    }
    if let Some(path) = rom {
        // A bad --rom is an error, not a reason to start the launcher.
        app.load(&path)?;
    }
    let result = window_loop(&mut app);
    // The directory last browsed is written here too, in case the window
    // closed while the browser was open.
    let _ = app.persist();
    app.leave_game()?;
    result
}

fn window_loop(app: &mut App) -> Result<(), String> {
    let (mut scale, mut title) = (app.cfg.scale, app.title());
    let mut win = open_window(scale, &title)?;
    let mut fb = Framebuffer::new(W, H);
    let mut presenter = Presenter::default();
    let mut pads = Gamepads::new();
    let mut held = PadButtons::default();
    let mut mouse = Mouse::default();
    let mut sound: Option<Sound> = None;
    let mut sound_wanted = false;
    let mut was_audible = false;
    while win.is_open() && !app.quit {
        if app.cfg.scale != scale {
            scale = app.cfg.scale;
            win = open_window(scale, &title)?;
            mouse = Mouse::default();
        }
        if app.title() != title {
            title = app.title();
            win.set_title(&title);
        }
        if app.cfg.sound != sound_wanted {
            sound_wanted = app.cfg.sound;
            sound = None;
            if sound_wanted {
                match Sound::open() {
                    Ok(s) => sound = Some(s),
                    Err(e) => app.say(format!("No sound: {e}")),
                }
            }
        }

        let before = std::mem::replace(&mut held, pads.poll());
        let pointer = mouse.poll(&win, render_factor(scale));
        let once = |key| win.is_key_pressed(key, KeyRepeat::No);
        if matches!(app.screen, Screen::Running) {
            for key in [
                Key::F5,
                Key::F9,
                Key::F12,
                Key::F2,
                Key::F3,
                Key::F4,
                Key::F,
                Key::Escape,
                Key::P,
            ] {
                if once(key) && matches!(app.screen, Screen::Running) {
                    app.hotkey(key);
                }
            }
            if matches!(app.screen, Screen::Running) {
                app.stylus(mouse.last, mouse.clicked, mouse.down);
            }
            if held.menu_combo(before) && matches!(app.screen, Screen::Running) {
                app.key(UiKey::Escape);
            }
        } else {
            // Escape does not repeat: held, it would open and close menus.
            let keys = win
                .get_keys_pressed(KeyRepeat::Yes)
                .into_iter()
                .filter(|&k| k != Key::Escape || once(k));
            let shift = win.is_key_down(Key::LeftShift) || win.is_key_down(Key::RightShift);
            for key in keys
                .filter(|&k| match letter(k, shift) {
                    Some(c) => {
                        app.typed(c);
                        false
                    }
                    None => true,
                })
                .collect::<Vec<_>>()
                .into_iter()
                .filter_map(ui_key)
                .chain(held.menu_keys(before))
            {
                if !matches!(app.screen, Screen::Running) {
                    app.key(key);
                }
            }
            if let Some(input) = pointer
                && !matches!(app.screen, Screen::Running)
            {
                app.input(input);
            }
        }

        let running = matches!(app.screen, Screen::Running);
        if running {
            let pad = keyboard_pad(&win) | held.game();
            let fast = win.is_key_down(Key::Tab) || held.has(PadButtons::RT);
            let rewind = win.is_key_down(Key::R) || held.has(PadButtons::LT);
            app.emulate(pad, fast, rewind, Duration::from_millis(16));
        }
        if let Some(s) = &sound {
            let audible = running && app.audible();
            if audible {
                s.feed(app.samples());
            } else if was_audible {
                s.stop();
            }
            was_audible = audible;
            if let Some(e) = s.trouble() {
                app.say(e);
            }
        }
        app.draw(&mut fb);
        let r = render_factor(scale);
        win.update_with_buffer(presenter.image(app, &fb, r), W * r, H * r)
            .map_err(|e| format!("window update failed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::counting_rom;

    /// Memory the test game leaves alone.
    const SPOT: u32 = 0x0220_0000;

    /// Choose a launcher or pause-menu item, wherever it is.
    fn launch(app: &mut App, item: Launch) {
        app.launcher.selected = app.launch.iter().position(|l| *l == item).unwrap();
        app.key(UiKey::Enter);
    }
    fn choose(app: &mut App, item: Pause) {
        assert!(matches!(app.screen, Screen::Paused));
        app.pause.selected = PAUSE.iter().position(|p| *p == item).unwrap();
        app.key(UiKey::Enter);
    }
    /// One frame, whatever the clock says.
    fn frame(app: &mut App) {
        app.sample_buf.clear();
        app.step(0);
    }
    fn game(app: &mut App) -> &mut Console {
        app.machine.as_mut().unwrap()
    }
    fn frames(app: &App) -> u64 {
        app.machine.as_ref().unwrap().frame().number
    }

    /// A folder of its own, gone after the test, with a game in it.
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
    fn fixture(name: &str) -> (Dir, PathBuf, App) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ezds-app-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, counting_rom()).unwrap();
        let mut app = App::new(dir.clone());
        app.load(&path).unwrap();
        (Dir(dir), path, app)
    }

    #[test]
    fn launcher_browse_cancel_and_quit() {
        let mut app = App::new(std::env::temp_dir());
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Browser(_)));
        app.key(UiKey::Escape);
        assert!(matches!(app.screen, Screen::Launcher));
        launch(&mut app, Launch::Quit);
        assert!(app.quit);
    }

    #[test]
    fn failed_load_keeps_the_screen_and_machine() {
        let mut app = App::new(std::env::temp_dir());
        assert!(app.load(Path::new("/definitely-not-a-ds-rom")).is_err());
        assert!(matches!(app.screen, Screen::Launcher) && app.machine.is_none());
    }

    #[test]
    fn a_game_save_is_written_while_playing_only_when_it_changed() {
        let (dir, path, mut app) = fixture("game.nds");
        let file = dir.0.join("saves/game.nds.sav");
        let long_ago = Instant::now().checked_sub(SAVE_EVERY).unwrap();
        app.saved_at = long_ago;
        app.emulate(0, false, false, Duration::ZERO);
        assert!(!file.exists(), "nothing to save yet");
        game(&mut app).change_backup(&[0x42; 512]);
        app.emulate(0, false, false, Duration::ZERO);
        assert!(!file.exists(), "not on every tick");
        app.saved_at = long_ago;
        app.emulate(0, false, false, Duration::ZERO);
        assert_eq!(std::fs::read(&file).unwrap(), [0x42; 512]);
        // It is there next time, and written when a game is left.
        game(&mut app).change_backup(&[0x43; 512]);
        app.load(&path).unwrap();
        assert_eq!(game(&mut app).backup(), [0x43; 512]);
        // One that cannot be one is refused, and left alone.
        std::fs::File::create(&file)
            .unwrap()
            .set_len(1 << 26)
            .unwrap();
        let mut fresh = App::new(dir.0.clone());
        assert!(fresh.load(&path).unwrap_err().contains(".sav"));
        assert!(fresh.machine.is_none());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 1 << 26);
    }

    #[test]
    fn cheats_are_typed_used_and_kept_for_their_game() {
        let (dir, path, mut app) = fixture("game.nds");
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Cheats);
        app.key(UiKey::Enter); // the only item adds one
        assert!(matches!(app.screen, Screen::TypeCheat(_)));
        "02200000".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Enter);
        assert!(
            app.message.contains("Not a code")
                && matches!(&app.screen, Screen::TypeCheat(t) if t == "02200000")
        );
        " 00000045 all of it".chars().for_each(|c| app.typed(c));
        app.key(UiKey::Back);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items[0], "[x] all of i");
        assert_eq!(app.message, "");
        frame(&mut app);
        assert_eq!(game(&mut app).peek(SPOT), 0x45);
        app.draw(&mut Framebuffer::new(W, H));
        // The next start has it; another game does not.
        let mut again = App::new(dir.0.clone());
        again.load(&path).unwrap();
        frame(&mut again);
        assert_eq!(game(&mut again).peek(SPOT), 0x45);
        let other = dir.0.join("other.nds");
        std::fs::copy(&path, &other).unwrap();
        again.load(&other).unwrap();
        assert!(again.cheats.codes().is_empty());
        // Off, and then away.
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items[0], "[ ] all of i");
        game(&mut app).poke(SPOT, 1);
        frame(&mut app);
        assert_eq!(game(&mut app).peek(SPOT), 1);
        app.key(UiKey::Up);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.title, "Remove which?");
        app.key(UiKey::Home);
        app.key(UiKey::Enter);
        assert_eq!(app.cheat_menu.items, ["Add a code..."]);
        app.key(UiKey::Escape);
        assert!(matches!(app.screen, Screen::Paused));
    }

    #[test]
    fn keys_have_their_letters() {
        let keys = [
            Key::A,
            Key::Key0,
            Key::NumPad7,
            Key::Minus,
            Key::Space,
            Key::Equal,
            Key::Enter,
            Key::F5,
            Key::Up,
        ];
        let typed: Vec<_> = keys.into_iter().map(|k| letter(k, false)).collect();
        assert_eq!(
            typed,
            [
                Some('a'),
                Some('0'),
                Some('7'),
                Some('-'),
                Some(' '),
                Some('+'),
                None,
                None,
                None
            ]
        );
        assert_eq!(letter(Key::A, true), Some('A'));
    }

    #[test]
    fn four_slots_save_and_load_independently() {
        let (_dir, _, mut app) = fixture("a.b.nds");
        for slot in 1..=SLOTS {
            game(&mut app).poke(SPOT, slot as u32);
            app.save_slot(slot).unwrap();
        }
        assert!(
            app.slot_path(1)
                .unwrap()
                .ends_with("states/a.b.nds.1.state")
        );
        for slot in 1..=SLOTS {
            app.load_slot(slot).unwrap();
            assert_eq!(game(&mut app).peek(SPOT), slot as u32);
        }
        // The menu lists all four and labels empties.
        std::fs::remove_file(app.slot_path(2).unwrap()).unwrap();
        app.refresh_slots(false);
        assert_eq!(app.slots.items.len(), SLOTS);
        assert!(app.slots.items[1].contains("empty") && !app.slots.items[0].contains("empty"));
        app.screenshot();
        app.screenshot();
        let shot = |n| app.home.join(format!("screens/a.b.nds-{n}.png")).exists();
        assert!(shot(0) && shot(1));
    }

    #[test]
    fn a_save_replaced_by_a_slot_comes_back_from_the_menu() {
        let (dir, _, mut app) = fixture("replaced.nds");
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Restore);
        assert!(matches!(app.screen, Screen::Paused) && !app.message.is_empty());
        game(&mut app).change_backup(&[1; 512]);
        app.save_slot(1).unwrap();
        game(&mut app).change_backup(&[2; 512]);
        app.load_slot(1).unwrap();
        assert_eq!(game(&mut app).backup(), [1; 512]);
        choose(&mut app, Pause::Restore);
        assert!(matches!(app.screen, Screen::Running));
        assert_eq!(game(&mut app).backup(), [2; 512]);
        app.leave_game().unwrap();
        let file = |name: &str| std::fs::read(dir.0.join("saves").join(name)).unwrap();
        assert_eq!(file("replaced.nds.sav"), [2; 512]);
        assert_eq!(file("replaced.nds.sav.replaced"), [1; 512]);
    }

    #[test]
    fn a_damaged_slot_leaves_the_game_alone() {
        let (_dir, _, mut app) = fixture("slot.nds");
        let before = game(&mut app).save();
        let slot = app.slot_path(1).unwrap();
        write(&slot, &before[..before.len() - 5]).unwrap();
        assert!(app.load_slot(1).is_err());
        assert!(game(&mut app).save() == before);
    }

    #[test]
    fn fast_forward_runs_ahead_and_rewind_goes_back() {
        let (_dir, _, mut app) = fixture("rewind.nds");
        for _ in 0..35 {
            frame(&mut app);
        }
        app.emulate(0, true, false, Duration::from_millis(1));
        assert!(app.samples().is_empty() && frames(&app) > 35);
        let mut seen = Vec::new();
        for _ in 0..REWIND_TICKS * 6 {
            app.emulate(0, true, true, Duration::ZERO);
            seen.push(frames(&app));
        }
        // Each step shows the picture after a snapshot: rewind wins.
        assert!(seen.is_sorted_by(|a, b| a >= b), "{seen:?}");
        assert_eq!(seen.last(), Some(&1));
    }

    #[test]
    fn changing_the_timeline_forgets_the_rewind_history() {
        let (_dir, path, mut app) = fixture("history.nds");
        frame(&mut app);
        assert_eq!(app.rewind.len(), 1);
        app.save_slot(1).unwrap();
        app.load_slot(1).unwrap();
        assert!(app.rewind.is_empty());
        frame(&mut app);
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Reset);
        assert!(app.rewind.is_empty() && frames(&app) == 0);
        frame(&mut app);
        app.load(&path).unwrap();
        assert!(app.rewind.is_empty());
    }

    #[test]
    fn frames_follow_the_clock_and_the_speed() {
        let (_dir, path, mut app) = fixture("pace.nds");
        // Slow enough that a busy computer is still in time.
        app.pacer.set_fps(0.01);
        app.emulate(0, false, false, Duration::from_secs(1));
        assert_eq!(frames(&app), 0, "nothing is due yet");
        app.pacer.set_fps(crate::pace::DS_FPS);
        std::thread::sleep(Duration::from_millis(60));
        app.emulate(0, false, false, Duration::from_secs(1));
        assert!(frames(&app) > 0 && !app.samples().is_empty());
        app.hotkey(Key::F);
        assert_eq!(
            (app.boost, app.pacer.fps()),
            (2, Some(2.0 * crate::pace::DS_FPS))
        );
        std::thread::sleep(Duration::from_millis(30));
        app.emulate(0, false, false, Duration::from_secs(1));
        assert!(app.samples().is_empty(), "no sound at x2");
        app.load(&path).unwrap();
        assert_eq!(app.boost, 1, "a game starts at normal speed");
    }

    #[test]
    fn hotkeys_save_load_and_change_the_picture() {
        let (_dir, _, mut app) = fixture("keys.nds");
        app.hotkey(Key::F9);
        assert_eq!(app.message, "Slot 1 is empty");
        game(&mut app).poke(SPOT, 77);
        app.hotkey(Key::F5);
        game(&mut app).poke(SPOT, 0);
        app.hotkey(Key::F9);
        assert_eq!(game(&mut app).peek(SPOT), 77);
        app.hotkey(Key::F2);
        app.hotkey(Key::F3);
        assert_eq!(
            (app.cfg.filter, app.cfg.screens),
            (Filter::Scale2x, Screens::StackedSwapped)
        );
        app.hotkey(Key::P);
        assert!(matches!(app.screen, Screen::Paused));
    }

    #[test]
    fn settings_change_from_the_menu_and_are_kept() {
        let (dir, _, mut app) = fixture("settings.nds");
        app.key(UiKey::Escape);
        for item in [
            Pause::Status,
            Pause::Sound,
            Pause::Cap,
            Pause::Size,
            Pause::Filter,
            Pause::Screens,
            Pause::Accel,
        ] {
            choose(&mut app, item);
        }
        let kept = Config::load_from(&dir.0.join("ui.conf"));
        assert_eq!(
            (kept.status, kept.sound, kept.fps_cap, kept.scale),
            (false, false, 120, 4)
        );
        assert_eq!(
            (kept.filter, kept.screens),
            (Filter::Scale2x, Screens::StackedSwapped)
        );
        // Not every computer that runs this has OpenGL.
        let started = app.message == "Acceleration: 2x";
        assert!(started || app.message.starts_with("No acceleration: "));
        assert_eq!(kept.accel, if started { 2 } else { 0 });
        choose(&mut app, Pause::Speed);
        assert_eq!(app.pacer.fps(), Some(240.0), "the speed multiplies the cap");
        choose(&mut app, Pause::Controls);
        assert!(matches!(app.screen, Screen::Help));
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Paused));
    }

    #[test]
    fn the_lid_closes_from_the_menu_and_opens_by_itself() {
        let (_dir, _, mut app) = fixture("lid.nds");
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Lid);
        assert!(matches!(app.screen, Screen::Running));
        for _ in 0..LID_FRAMES {
            frame(&mut app);
            assert!(game(&mut app).lid_closed());
        }
        frame(&mut app);
        assert!(!game(&mut app).lid_closed());
    }

    #[test]
    fn the_mouse_is_the_stylus() {
        let (_dir, _, mut app) = fixture("stylus.nds");
        let (x, y) = (128 + 40, 224 + 50);
        // Held since before, as after a click in the menu: nothing.
        app.stylus(Some((x, y)), false, true);
        assert_eq!(app.pen, None);
        // On the other screen: nothing.
        app.stylus(Some((x, 40)), true, true);
        assert_eq!(app.pen, None);
        // It stays on the touch screen when dragged off it.
        app.stylus(Some((x, y)), true, true);
        assert_eq!(app.pen, Some((40, 50)));
        app.stylus(Some((x, 40)), false, true);
        assert_eq!(app.pen, Some((40, 0)));
        app.stylus(None, false, true);
        assert_eq!(app.pen, Some((40, 0)));
        for _ in 0..TAP {
            app.stylus(None, false, false);
            assert!(app.pen.is_some(), "a short click lasts a few frames");
            frame(&mut app);
        }
        frame(&mut app);
        assert_eq!(app.pen, None);
    }

    #[test]
    fn the_mouse_chooses_menu_items() {
        let mut app = App::new(std::env::temp_dir());
        app.draw(&mut Framebuffer::new(W, H));
        let i = app
            .launch
            .iter()
            .position(|l| *l == Launch::Controls)
            .unwrap();
        let x = W as i32 / 2;
        let y = 2
            + (0..H as i32)
                .find(|&y| app.launcher.item_at(x, y) == Some(i))
                .unwrap();
        app.input(Input::Mouse {
            x,
            y,
            clicked: false,
        });
        assert_eq!(app.launcher.selected, i);
        app.input(Input::Mouse {
            x,
            y,
            clicked: true,
        });
        assert!(matches!(app.screen, Screen::Help));
        app.input(Input::Mouse {
            x: 1,
            y: 1,
            clicked: true,
        });
        assert!(matches!(app.screen, Screen::Launcher));
    }

    #[test]
    fn load_state_on_the_launcher_opens_the_last_game() {
        let (_dir, _, mut app) = fixture("resume.nds");
        game(&mut app).poke(SPOT, 9);
        assert!(app.use_slot(true, 1));
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Launcher);
        launch(&mut app, Launch::LoadState);
        assert!(matches!(app.screen, Screen::Slots { save: false }));
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running));
        assert_eq!(game(&mut app).peek(SPOT), 9);
    }

    #[test]
    fn recent_games_are_on_the_launcher_until_they_are_gone() {
        let (dir, path, mut app) = fixture("recent.nds");
        app.screen = Screen::Launcher;
        assert_eq!(app.launch[0], Launch::Recent(path.clone()));
        assert_eq!(app.launcher.items[0], "Play recent.nds");
        app.machine = None;
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Running) && app.machine.is_some());
        let conf = dir.0.join("ui.conf");
        let saved = Config::load_from(&conf);
        assert_eq!(saved.recent, std::slice::from_ref(&path));
        assert_eq!(saved.last_dir.as_deref(), Some(dir.0.as_path()));
        std::fs::remove_file(&path).unwrap();
        app.machine = None;
        app.screen = Screen::Launcher;
        app.key(UiKey::Enter);
        assert!(matches!(app.screen, Screen::Launcher) && !app.message.is_empty());
        assert_eq!(app.launch[0], Launch::Browse);
        assert!(Config::load_from(&conf).recent.is_empty());
    }

    #[test]
    fn an_unreadable_settings_file_is_never_overwritten() {
        let (dir, path, _) = fixture("cfg.nds");
        let conf = dir.0.join("ui.conf");
        // A folder in place of the file cannot be read.
        std::fs::remove_file(&conf).unwrap();
        std::fs::create_dir(&conf).unwrap();
        let mut app = App::with_config(dir.0.clone(), Config::load_from(&conf), dir.0.clone());
        app.load(&path).unwrap();
        assert!(
            app.message.contains("Settings not saved"),
            "{}",
            app.message
        );
        assert!(conf.is_dir());
    }

    /// A surface showing `pixels`, as `App::draw` makes it.
    fn surface(pixels: &[u32], screens: Screens) -> Framebuffer {
        let mut fb = Framebuffer::new(W, H);
        fb.clear(color::BG);
        screens.paint(&mut fb, pixels);
        fb
    }

    #[test]
    fn compose_takes_the_filtered_game_and_keeps_ui_pixels() {
        let pixels: Vec<u32> = (0..256 * 384)
            .map(|i: u32| i.wrapping_mul(2654435) & 0xff_ffff)
            .collect();
        for screens in Screens::ALL {
            let hi = [0x0100_0000, 0x0200_0000]
                .map(|n| (0..256 * 192 * 4).map(|i| i | n).collect::<Vec<u32>>());
            let mut fb = surface(&pixels, screens);
            fb.set_pixel(200, 200, 0xabcdef); // a UI pixel over the game
            let mut out = Vec::new();
            let game = Shown {
                pixels: &pixels,
                screens,
                dim: false,
            };
            compose(
                fb.as_u32_slice(),
                Some(game),
                Some(([&hi[0], &hi[1]], 2)),
                2,
                &mut out,
            );
            for (i, &p) in out.iter().enumerate() {
                let (x, y) = (i % (W * 2), i / (W * 2));
                let on = screens.corners().iter().position(|&(l, t)| {
                    (l * 2..l * 2 + 512).contains(&x) && (t * 2..t * 2 + 384).contains(&y)
                });
                let want = match on {
                    _ if (x / 2, y / 2) == (200, 200) => 0xabcdef,
                    Some(n) => {
                        let (l, t) = screens.corners()[n];
                        hi[n][(y - t * 2) * 512 + x - l * 2]
                    }
                    None => color::BG,
                };
                assert_eq!(p, want, "{screens:?} ({x}, {y})");
            }
        }
    }

    #[test]
    fn compose_dims_the_filtered_game_behind_menus() {
        let pixels = vec![0x123456; 256 * 384];
        let mut fb = surface(&pixels, Screens::Stacked);
        draw::shade(&mut fb, 0, 0, W, H, color::BG, DIM);
        let hi = vec![0xffffff; 256 * 192 * 4];
        let mut out = Vec::new();
        let game = Shown {
            pixels: &pixels,
            screens: Screens::Stacked,
            dim: true,
        };
        compose(
            fb.as_u32_slice(),
            Some(game),
            Some(([&hi, &hi], 2)),
            2,
            &mut out,
        );
        let white = draw::mix(0xffffff, color::BG, DIM);
        assert_eq!(out.iter().filter(|&&p| p == white).count(), 256 * 384 * 4);
    }

    /// Every screen draws, at every window size and with a filter.
    #[test]
    fn every_screen_draws() {
        let (_dir, path, _) = fixture("screens.nds");
        let mut app = App::new(path.parent().unwrap().into());
        let mut presenter = Presenter::default();
        let mut fb = Framebuffer::new(W, H);
        let mut show = |app: &mut App| {
            for (r, filter) in [(1, Filter::Crt), (2, Filter::Nearest), (4, Filter::Xbr)] {
                app.cfg.filter = filter;
                app.draw(&mut fb);
                assert_eq!(presenter.image(app, &fb, r).len(), W * r * H * r);
            }
        };
        show(&mut app);
        launch(&mut app, Launch::Browse);
        show(&mut app);
        app.load(&path).unwrap();
        frame(&mut app);
        show(&mut app);
        // With acceleration, where there is OpenGL.
        for _ in accel::SCALES {
            app.next_accel();
            frame(&mut app);
            show(&mut app);
        }
        app.key(UiKey::Escape);
        show(&mut app);
        choose(&mut app, Pause::Controls);
        show(&mut app);
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Save);
        show(&mut app);
        // The paused game is behind the slots.
        let pixel = app.machine.as_ref().unwrap().frame().pixels[0];
        app.draw(&mut fb);
        assert_eq!(fb.pixel(128, 32), draw::mix(pixel, color::BG, DIM));
    }

    /// Writes what the screens look like, to look at by hand:
    /// `EZDS_PREVIEW_ROM=game.nds EZDS_PREVIEW_OUT=dir cargo test --features window preview -- --ignored`
    #[test]
    #[ignore = "writes pictures for a person to look at"]
    fn preview() {
        let rom = PathBuf::from(std::env::var("EZDS_PREVIEW_ROM").unwrap());
        let out = PathBuf::from(std::env::var("EZDS_PREVIEW_OUT").unwrap());
        let mut app = App::with_config(
            rom.parent().unwrap().into(),
            Config::default(),
            out.join("home"),
        );
        let mut fb = Framebuffer::new(W, H);
        let mut presenter = Presenter::default();
        let mut shot = |app: &mut App, name: &str| {
            app.draw(&mut fb);
            let image = presenter.image(app, &fb, 2);
            let mut ppm = format!("P6 {} {} 255\n", W * 2, H * 2).into_bytes();
            ppm.extend(
                image
                    .iter()
                    .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]),
            );
            std::fs::write(out.join(format!("ui-{name}.ppm")), ppm).unwrap();
        };
        shot(&mut app, "first");
        launch(&mut app, Launch::Browse);
        shot(&mut app, "browser");
        app.load(&rom).unwrap();
        for _ in 0..600 {
            frame(&mut app);
        }
        shot(&mut app, "running");
        app.next_accel();
        app.message.clear();
        frame(&mut app);
        shot(&mut app, "accelerated");
        app.save_slot(1).unwrap();
        app.cfg.filter = Filter::Xbr;
        app.cfg.screens = Screens::Sides;
        app.say("Screens: side by side");
        shot(&mut app, "sides");
        app.message.clear();
        app.key(UiKey::Escape);
        shot(&mut app, "paused");
        choose(&mut app, Pause::Save);
        shot(&mut app, "slots");
        app.key(UiKey::Escape);
        choose(&mut app, Pause::Controls);
        shot(&mut app, "controls");
        app.key(UiKey::Escape);
        app.cheats =
            Cheats::from_text("[x] 02001234:00000063 Infinite lives\n[ ] 12001234:00000001\n");
        choose(&mut app, Pause::Cheats);
        shot(&mut app, "cheats");
        app.screen = Screen::TypeCheat("02001234 00000063 Inf".into());
        shot(&mut app, "typing");
        app.screen = Screen::Paused;
        choose(&mut app, Pause::Launcher);
        shot(&mut app, "launcher");
    }

    /// What rewind costs in a real game: `EZDS_PREVIEW_ROM=game.nds cargo test
    /// --release --features window rewind_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures"]
    fn rewind_cost() {
        let rom = PathBuf::from(std::env::var("EZDS_PREVIEW_ROM").unwrap());
        let mut c = Console::from_rom(crate::romzip::read(&rom).unwrap()).unwrap();
        for _ in 0..600 {
            c.run_frame();
        }
        let mut rewind = Rewind::new();
        let (mut all, mut most) = (Duration::ZERO, Duration::ZERO);
        for _ in 0..600 {
            let t = Instant::now();
            rewind.record(&c);
            all += t.elapsed();
            most = most.max(t.elapsed());
            c.run_frame();
        }
        println!(
            "{:?} a frame, at most {most:?}, {} MB kept",
            all / 600,
            rewind.bytes() >> 20
        );
        let t = Instant::now();
        assert!(rewind.step_back(&mut c));
        println!("a step back takes {:?}", t.elapsed());
    }
}
