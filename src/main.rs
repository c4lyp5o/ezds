//! Command line and window entry point.
use ezds::{
    accel::SCALES,
    console::{Button, Console},
    romzip,
    ui::config::write_file,
    video::Filter,
};
use std::path::PathBuf;
fn main() {
    if let Err(e) = run() {
        eprintln!("ezds: {e}");
        std::process::exit(1)
    }
}
fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1).peekable();
    let mut ui = args.peek().is_none() && cfg!(feature = "window");
    let (mut rom, mut dump, mut load, mut save) = (None, None, None, None);
    let (mut load_ram, mut save_ram, mut wav) = (None, None, None);
    let (mut presses, mut touches) = (vec![], vec![]);
    let mut frames = 60u64;
    let mut scale = 1;
    let mut filter = Filter::Nearest;
    let mut accelerate = 0;
    while let Some(a) = args.next() {
        let mut next = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--rom" => rom = Some(PathBuf::from(next()?)),
            "--frames" => frames = next()?.parse().map_err(|_| "invalid frame count")?,
            "--dump" => dump = Some(next()?),
            "--dump-scale" => {
                scale = next()?
                    .parse()
                    .ok()
                    .filter(|v| (1..=8).contains(v))
                    .ok_or("expected scale 1-8")?
            }
            "--filter" => filter = Filter::from_name(&next()?).ok_or("unknown filter")?,
            "--accelerate" => {
                accelerate = next()?
                    .parse()
                    .ok()
                    .filter(|v| SCALES.contains(v))
                    .ok_or("expected acceleration 0, 2 or 4")?
            }
            "--load-state" => load = Some(next()?),
            "--save-state" => save = Some(PathBuf::from(next()?)),
            "--load-ram" => load_ram = Some(PathBuf::from(next()?)),
            "--save-ram" => save_ram = Some(PathBuf::from(next()?)),
            "--wav" => wav = Some(PathBuf::from(next()?)),
            "--press" => {
                let (names, span) = timed(&next()?)?;
                let mut bits = 0;
                for name in names.split('+') {
                    bits |= button(name).ok_or_else(|| format!("unknown button {name}"))?;
                }
                presses.push((bits, span));
            }
            "--touch" => {
                let (point, span) = timed(&next()?)?;
                let point = point
                    .split_once(',')
                    .and_then(|(x, y)| Some((x.parse::<u8>().ok()?, y.parse::<u8>().ok()?)))
                    .filter(|&(_, y)| y < 192)
                    .ok_or("expected a point like 128,96")?;
                touches.push((point, span));
            }
            "--ui" | "--window" => ui = true,
            "-V" | "--version" => {
                println!("ezds {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "--help" => {
                println!(
                    "ezds --rom FILE.nds [--frames N] [--dump FILE.png] [--filter NAME] [--dump-scale 1-8] [--accelerate 2|4] [--load-state FILE] [--save-state FILE] [--load-ram FILE] [--save-ram FILE] [--wav FILE] [--press A+UP@FIRST-LAST]... [--touch X,Y@FIRST-LAST]...\nezds --ui [--rom FILE]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown option {a}")),
        }
    }
    if ui {
        #[cfg(feature = "window")]
        return ezds::ui::app::run(rom);
        #[cfg(not(feature = "window"))]
        return Err("rebuild with --features window".into());
    }
    let mut c = Console::from_rom(romzip::read(&rom.ok_or("choose a game with --rom")?)?)?;
    if let Some(path) = load_ram {
        c.load_backup(&std::fs::read(path).map_err(|e| e.to_string())?)?
    }
    if let Some(path) = load {
        c.load(&std::fs::read(path).map_err(|e| e.to_string())?)?
    }
    if accelerate != 0 {
        c.accelerate(accelerate)?
    }
    c.set_capture(wav.is_some());
    for _ in 0..frames {
        let now = c.frame().number;
        let pad = presses.iter().filter(|(_, span)| span.contains(&now));
        c.set_pad(pad.fold(0, |all, (bits, _)| all | bits));
        let pen = touches.iter().find(|(_, span)| span.contains(&now));
        c.set_touch(pen.map(|&(point, _)| point));
        c.run_frame()
    }
    if let Some(path) = dump {
        c.frame().shown().write_filtered_png(path, scale, filter)?
    }
    if let Some(path) = wav {
        let mut samples = Vec::new();
        c.drain_into(&mut samples);
        write_wav(&path, &samples)?
    }
    if let Some(path) = save_ram {
        write_file(&path, c.backup()).map_err(|e| e.to_string())?
    }
    if let Some(path) = save {
        write_file(&path, &c.save()).map_err(|e| e.to_string())?
    }
    Ok(())
}

/// Write stereo samples as a PCM WAV.
fn write_wav(path: &std::path::Path, samples: &[i16]) -> Result<(), String> {
    let rate = ezds::sound::RATE.round() as u32;
    let length = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + length as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + length).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes()); // bytes per second
    out.extend_from_slice(&4u16.to_le_bytes()); // bytes per stereo sample
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&length.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    write_file(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

/// Split `WHAT@FIRST-LAST`. The frames count from power on.
fn timed(text: &str) -> Result<(String, std::ops::RangeInclusive<u64>), String> {
    text.split_once('@')
        .and_then(|(what, span)| {
            let (first, last) = span.split_once('-')?;
            Some((what.into(), first.parse().ok()?..=last.parse().ok()?))
        })
        .ok_or_else(|| format!("expected {text} to end in @FIRST-LAST"))
}

fn button(name: &str) -> Option<u16> {
    Some(match name.to_ascii_uppercase().as_str() {
        "A" => Button::A,
        "B" => Button::B,
        "X" => Button::X,
        "Y" => Button::Y,
        "L" => Button::L,
        "R" => Button::R,
        "START" => Button::START,
        "SELECT" => Button::SELECT,
        "BLOW" => Button::BLOW,
        "LID" => Button::LID,
        "UP" => Button::UP,
        "DOWN" => Button::DOWN,
        "LEFT" => Button::LEFT,
        "RIGHT" => Button::RIGHT,
        _ => return None,
    })
}
