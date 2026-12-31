//! The Android side: the event loop, input translation, the window, sound
//! and the calls into `EzActivity` (Java) for the file picker and the dialog
//! that asks for a cheat code.

use std::mem::MaybeUninit;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};

use android_activity::input::{Axis, InputEvent, KeyAction, Keycode, MotionAction, Source};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent, WindowManagerFlags};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;

use ezds::fb::Framebuffer;
use ezds::ui::audio::Sound;

use crate::app::{App, Key, Picked, Request, Touch};
use crate::overlay::Scene;

#[unsafe(no_mangle)]
fn android_main(android: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("ezds"),
    );
    android.set_window_flags(
        WindowManagerFlags::KEEP_SCREEN_ON,
        WindowManagerFlags::empty(),
    );
    let files = android
        .internal_data_path()
        .unwrap_or_else(|| "/data/local/tmp/ezds".into());

    let mut app: Option<App> = None;
    let mut window: Option<NativeWindow> = None;
    let mut screen = (0usize, 0usize);
    let mut resumed = false;
    let mut sound: Option<Sound> = None;
    // Sound that failed is tried again after a second, or the next Resume.
    let mut sound_failed: Option<Instant> = None;
    let painter = Painter::new();
    let mut quit = false;
    // Android 13 and newer also hand Back to EzActivity's callback, which
    // `java::take_back` reads; the key event would make it count twice.
    let back_by_callback = android.config().sdk_version() >= 33;

    while !quit {
        // Flat out while a game runs (the pacer sleeps between frames);
        // otherwise wake a few times a second for the picker and toasts.
        let playing = resumed && window.is_some() && app.as_ref().is_some_and(App::playing);
        // While the game follows the screen, its next refresh ends the wait.
        let follows = app.as_ref().is_some_and(App::follows_screen);
        let timeout = Some(if playing && !follows {
            Duration::ZERO
        } else {
            Duration::from_millis(50)
        });
        vsync::want(playing);
        android.poll_events(timeout, |event| {
            let PollEvent::Main(main) = event else { return };
            match main {
                MainEvent::InitWindow { .. } => {
                    // A new window starts at its own size: set it up again.
                    window = android.native_window();
                    screen = (0, 0);
                }
                MainEvent::TerminateWindow { .. } => {
                    // The window is gone once this returns.
                    painter.wait();
                    window = None
                }
                MainEvent::Resume { .. } => {
                    resumed = true;
                    sound_failed = None;
                    if let Some(a) = &mut app {
                        a.resume();
                    }
                }
                MainEvent::Pause => {
                    resumed = false;
                    sound = None;
                    if let Some(a) = &mut app {
                        a.suspend();
                    }
                }
                MainEvent::SaveState { .. } | MainEvent::Stop => {
                    if let Some(a) = &mut app {
                        a.suspend();
                    }
                }
                MainEvent::Destroy => quit = true,
                _ => {}
            }
        });
        if quit {
            break;
        }
        let Some(win) = &window else { continue };

        // The canvas follows the window (rotation, split screen).
        let now = (win.width().max(1) as usize, win.height().max(1) as usize);
        let canvas = App::canvas_for(now.0, now.1);
        let app = app.get_or_insert_with(|| App::new(files.clone(), canvas));
        if now != screen || canvas != app.canvas() {
            screen = now;
            painter.wait();
            log::info!(
                "window {}x{}, canvas {}x{}",
                now.0,
                now.1,
                canvas.0,
                canvas.1
            );
            let _ = win.set_buffers_geometry(
                canvas.0 as i32,
                canvas.1 as i32,
                Some(HardwareBufferFormat::R8G8B8A8_UNORM),
            );
            app.resize(canvas);
        }
        app.set_top(java::top(&android) * canvas.1 / screen.1);
        let to_canvas = (
            canvas.0 as f32 / screen.0 as f32,
            canvas.1 as f32 / screen.1 as f32,
        );

        if let Ok(mut events) = android.input_events_iter() {
            while events.next(|e| input(app, e, to_canvas, back_by_callback)) {}
        }
        if java::take_back(&android) {
            if app.key(Key::Back, true) {
                app.key(Key::Back, false);
            } else {
                // Nothing to go back to: leave, as Back does elsewhere.
                java::call(&android, "finish");
            }
        }
        if app.waiting_for_picker()
            && let Some(p) = java::take_picked(&android)
        {
            log::info!("picked: {p:?}");
            app.picked(p);
        }
        if app.waiting_for_cheat()
            && let Some(typed) = java::take_cheat(&android)
        {
            app.typed_cheat(typed);
        }
        for r in app.take_requests() {
            match r {
                Request::AskCheat { code, name } => java::ask_cheat(&android, &code, &name),
                Request::OpenPicker => java::call(&android, "openRom"),
                Request::KeepSaves => java::call(&android, "keepSaves"),
                Request::OpenSaves => java::call(&android, "openSaves"),
            }
        }
        if !resumed {
            continue;
        }

        // Sound follows the setting. A stream dies when headphones come or go.
        if let Some(why) = sound.as_ref().and_then(Sound::trouble) {
            log::warn!("{why}");
            sound = None;
            sound_failed = Some(Instant::now());
        }
        if !app.sound_on() {
            sound = None;
        } else if sound.is_none()
            && sound_failed.is_none_or(|t| t.elapsed() > Duration::from_secs(1))
        {
            match Sound::open() {
                Ok(s) => sound = Some(s),
                Err(e) => {
                    log::warn!("no sound: {e}");
                    sound_failed = Some(Instant::now());
                }
            }
        }

        if let Some(at) = vsync::take() {
            app.refreshed(at);
        }
        let new_picture = app.tick();
        let samples = app.take_samples();
        if let Some(s) = &sound
            && !samples.is_empty()
        {
            s.feed(&samples);
        }
        if app.playing() && app.follows_screen() && !new_picture {
            // A second copy of the last picture would only queue up.
            continue;
        }
        if let Some(scene) = app.scene() {
            painter.show(win, scene);
        } else {
            painter.wait();
            present(win, app.draw());
        }
        app.wait();
    }
}

enum Job {
    Show(NativeWindow, Box<Scene>),
    /// Answer when everything before this is done.
    Wait(SyncSender<()>),
}

/// Draws the running game on a thread of its own, so that the game does not
/// wait for the screen.
struct Painter(SyncSender<Job>);

impl Painter {
    fn new() -> Self {
        let (jobs, orders) = sync_channel(1);
        std::thread::Builder::new()
            .name("painter".into())
            .spawn(move || {
                let mut fb = Framebuffer::new(1, 1);
                let mut scalers = Default::default();
                for job in orders {
                    match job {
                        Job::Show(win, scene) => {
                            scene.draw(&mut fb, &mut scalers);
                            present(&win, &fb);
                        }
                        Job::Wait(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("no thread to draw on");
        Self(jobs)
    }

    /// Show this next. It is left out if the screen is two pictures behind.
    fn show(&self, win: &NativeWindow, scene: Scene) {
        let _ = self.0.try_send(Job::Show(win.clone(), Box::new(scene)));
    }

    /// Return once the window is no longer in use.
    fn wait(&self) {
        let (done, answer) = sync_channel(1);
        if self.0.send(Job::Wait(done)).is_ok() {
            let _ = answer.recv();
        }
    }
}

/// Copy the canvas into the window's buffer (RGBA bytes).
fn present(win: &NativeWindow, fb: &Framebuffer) {
    let Ok(mut buf) = win.lock(None) else { return };
    if buf.width() != fb.width() || buf.height() != fb.height() {
        // The new geometry has not reached this buffer yet; skip a frame.
        return;
    }
    let w = fb.width();
    let Some(lines) = buf.lines() else { return };
    for (line, src) in lines.zip(fb.as_u32_slice().chunks_exact(w)) {
        for (dst, &p) in line.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            let rgba = p >> 16 & 0xff | p & 0xff00 | (p & 0xff) << 16 | 0xff00_0000;
            *dst = rgba.to_le_bytes().map(MaybeUninit::new);
        }
    }
}

fn key_of(code: Keycode) -> Option<Key> {
    Some(match code {
        Keycode::DpadUp => Key::Up,
        Keycode::DpadDown => Key::Down,
        Keycode::DpadLeft => Key::Left,
        Keycode::DpadRight => Key::Right,
        Keycode::ButtonA | Keycode::DpadCenter | Keycode::Enter => Key::South,
        Keycode::ButtonB => Key::East,
        Keycode::ButtonX => Key::West,
        Keycode::ButtonY => Key::North,
        Keycode::ButtonStart => Key::Start,
        Keycode::ButtonSelect => Key::Select,
        Keycode::ButtonL1 => Key::L,
        Keycode::ButtonR1 => Key::R,
        Keycode::ButtonL2 | Keycode::ButtonR2 => Key::Speed,
        Keycode::Back | Keycode::Escape | Keycode::ButtonMode | Keycode::Menu => Key::Back,
        _ => return None,
    })
}

fn input(
    app: &mut App,
    event: &InputEvent,
    (sx, sy): (f32, f32),
    back_by_callback: bool,
) -> InputStatus {
    match event {
        InputEvent::KeyEvent(k) => {
            if back_by_callback && k.key_code() == Keycode::Back {
                return InputStatus::Handled;
            }
            let Some(key) = key_of(k.key_code()) else {
                return InputStatus::Unhandled;
            };
            let down = match k.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return InputStatus::Handled,
            };
            // Held keys repeat; only the first press counts.
            if down && k.repeat_count() > 0 {
                return InputStatus::Handled;
            }
            if app.key(key, down) {
                InputStatus::Handled
            } else {
                InputStatus::Unhandled
            }
        }
        InputEvent::MotionEvent(m) => {
            let source = m.source();
            if matches!(source, Source::Joystick | Source::Gamepad) {
                let p = m.pointer_at_index(0);
                let hat = (p.axis_value(Axis::HatX), p.axis_value(Axis::HatY));
                let stick = (p.axis_value(Axis::X), p.axis_value(Axis::Y));
                let pick = |h: f32, s: f32| if h.abs() > 0.5 { h } else { s };
                app.stick(pick(hat.0, stick.0), pick(hat.1, stick.1));
                return InputStatus::Handled;
            }
            let at = |i: usize| {
                let p = m.pointer_at_index(i);
                (
                    p.pointer_id(),
                    p.axis_value(Axis::X) * sx,
                    p.axis_value(Axis::Y) * sy,
                )
            };
            match m.action() {
                MotionAction::Down | MotionAction::PointerDown => {
                    let (id, x, y) = at(m.pointer_index());
                    app.touch(Touch::Down { id, x, y });
                }
                MotionAction::Up | MotionAction::PointerUp => {
                    let (id, x, y) = at(m.pointer_index());
                    app.touch(Touch::Up { id, x, y });
                }
                MotionAction::Move => {
                    for i in 0..m.pointer_count() {
                        let (id, x, y) = at(i);
                        app.touch(Touch::Move { id, x, y });
                    }
                }
                MotionAction::Cancel => app.touch(Touch::Cancel),
                _ => return InputStatus::Unhandled,
            }
            InputStatus::Handled
        }
        _ => InputStatus::Unhandled,
    }
}

/// When the screen refreshes, from Android's choreographer. It calls back on
/// this thread, from inside `poll_events`, which then returns.
mod vsync {
    use std::ffi::{c_long, c_void};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};

    /// The refresh not taken yet, 0 for none; whether the next one is asked
    /// for, and whether to go on asking.
    static AT: AtomicI64 = AtomicI64::new(0);
    static ASKED: AtomicBool = AtomicBool::new(false);
    static WANTED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn refreshed(at: c_long, _: *mut c_void) {
        AT.store(at, Relaxed);
        ASKED.store(false, Relaxed);
        // Ask again now: after a frame that took too long, the next refresh
        // would be gone, and half the frames with it.
        want(WANTED.load(Relaxed));
    }

    /// Whether to be told of every refresh.
    pub fn want(wanted: bool) {
        WANTED.store(wanted, Relaxed);
        if !wanted || ASKED.swap(true, Relaxed) {
            return;
        }
        // SAFETY: the main thread has a looper, which the choreographer
        // needs; the callback takes no data and lives for ever.
        unsafe {
            let choreographer = ndk_sys::AChoreographer_getInstance();
            if !choreographer.is_null() {
                ndk_sys::AChoreographer_postFrameCallback(
                    choreographer,
                    Some(refreshed),
                    std::ptr::null_mut(),
                );
            }
        }
    }

    pub fn take() -> Option<i64> {
        Some(AT.swap(0, Relaxed)).filter(|&at| at != 0)
    }
}

/// Calls into `EzActivity`.
mod java {
    use super::*;
    use jni::JavaVM;
    use jni::objects::{JObject, JString};

    fn with_activity<R>(
        android: &AndroidApp,
        f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<R>,
    ) -> Option<R> {
        // SAFETY: both pointers come from android-activity and stay valid
        // for the life of the app; the activity is a global reference.
        let vm = unsafe { JavaVM::from_raw(android.vm_as_ptr().cast()) }.ok()?;
        let mut env = vm.attach_current_thread_permanently().ok()?;
        let activity = unsafe { JObject::from_raw(android.activity_as_ptr().cast()) };
        let result = f(&mut env, &activity);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        match result {
            Ok(r) => Some(r),
            Err(e) => {
                log::warn!("java call failed: {e}");
                None
            }
        }
    }

    /// Whether Back was pressed (Android 13+ sends it here, not as a key).
    pub fn take_back(android: &AndroidApp) -> bool {
        with_activity(android, |env, a| {
            env.call_method(a, "takeBack", "()Z", &[])?.z()
        })
        .unwrap_or(false)
    }

    /// Screen pixels at the top that the status bar or the camera takes.
    pub fn top(android: &AndroidApp) -> usize {
        let top = with_activity(android, |env, a| {
            env.call_method(a, "topInset", "()I", &[])?.i()
        });
        top.unwrap_or(0).max(0) as usize
    }

    /// A method that takes nothing and returns nothing.
    pub fn call(android: &AndroidApp, method: &str) {
        with_activity(android, |env, a| {
            env.call_method(a, method, "()V", &[]).map(drop)
        });
    }

    pub fn ask_cheat(android: &AndroidApp, code: &str, name: &str) {
        with_activity(android, |env, a| {
            let (code, name) = (env.new_string(code)?, env.new_string(name)?);
            let types = "(Ljava/lang/String;Ljava/lang/String;)V";
            env.call_method(a, "askCheat", types, &[(&code).into(), (&name).into()])
                .map(drop)
        });
    }

    /// The code and name typed, `Some(None)` when cancelled, once it is done.
    pub fn take_cheat(android: &AndroidApp) -> Option<Option<(String, String)>> {
        with_activity(android, |env, a| {
            let v = env
                .call_method(a, "takeCheat", "()Ljava/lang/String;", &[])?
                .l()?;
            if v.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(v))?.into();
            let typed = s.split_once('\n');
            Ok(Some(typed.map(|(code, name)| (code.into(), name.into()))))
        })
        .flatten()
    }

    /// The picker's answer once it has one.
    pub fn take_picked(android: &AndroidApp) -> Option<Picked> {
        with_activity(android, |env, a| {
            let v = env
                .call_method(a, "takePicked", "()Ljava/lang/String;", &[])?
                .l()?;
            if v.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(v))?.into();
            Ok(Some(match s.strip_prefix('!') {
                _ if s.is_empty() => Picked::Cancelled,
                Some(err) => Picked::Failed(err.to_string()),
                None => Picked::File(s.into()),
            }))
        })
        .flatten()
    }
}
