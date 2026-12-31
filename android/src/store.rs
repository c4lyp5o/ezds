//! What the app keeps in its private storage: the ROMs it was given, their
//! saves, save states and a few settings.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use ezds::accel::SCALES;
use ezds::romzip::{self, Writer};
use ezds::ui::config::write_file;
use ezds::video::Filter;

use crate::layout::View;

/// What a file of exported saves holds, by folder and ending, in the order it is
/// written back: a place must be newer than its save.
const KEPT: [(&str, &str); 5] = [
    ("saves", "sav"),
    ("saves", "sav.replaced"),
    ("states", "state"),
    ("cheats", "txt"),
    ("states", "resume"),
];
const SAVE: usize = 0;
const REPLACED: usize = 1;
const PLACE: usize = 4;

/// Larger than any of them can be.
const MAX_KEPT: usize = 1 << 26;

/// The game that a file belongs to, and which of [`KEPT`] it is.
fn kept(folder: &str, file: &str) -> Option<(String, usize)> {
    KEPT.iter().enumerate().find_map(|(i, (dir, ext))| {
        let game = file.strip_suffix(ext)?.strip_suffix('.')?;
        let fine = folder == *dir && !game.is_empty() && !file.contains(['/', '\\', '\0']);
        fine.then(|| (game.to_string(), i))
    })
}

/// When a file was last written, if it is there.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The app's files directory and the layout under it.
#[derive(Clone, Debug)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Store { root }
    }

    /// ROMs copied in from the file picker.
    pub fn roms(&self) -> PathBuf {
        self.root.join("roms")
    }

    fn named(&self, dir: &str, rom: &Path, ext: &str) -> PathBuf {
        let name = rom
            .file_name()
            .map_or_else(|| "game".into(), |s| s.to_string_lossy());
        self.root.join(dir).join(format!("{name}.{ext}"))
    }

    /// The game's own save.
    pub fn save(&self, rom: &Path) -> PathBuf {
        self.named("saves", rom, "sav")
    }

    /// The save that a state replaced last.
    pub fn replaced(&self, rom: &Path) -> PathBuf {
        self.named("saves", rom, "sav.replaced")
    }

    /// The cheat codes.
    pub fn cheats(&self, rom: &Path) -> PathBuf {
        self.named("cheats", rom, "txt")
    }

    /// The save-state slot.
    pub fn state(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "state")
    }

    /// Where play stopped when the app last went to the background.
    pub fn resume(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "resume")
    }

    /// Whether the save is newer than the place kept: the app was killed since.
    /// Going back there would undo what was saved in the game.
    pub fn place_is_old(&self, rom: &Path) -> bool {
        modified(&self.save(rom)) > modified(&self.resume(rom))
    }

    /// Where the exported saves are until they are copied to where they go.
    pub fn export_file(&self) -> PathBuf {
        self.root.join("export.zip")
    }

    /// The files to export, by game.
    fn keepsakes(&self) -> BTreeMap<(String, usize), PathBuf> {
        let mut all = BTreeMap::new();
        for folder in BTreeSet::from(KEPT.map(|(dir, _)| dir)) {
            for file in std::fs::read_dir(self.root.join(folder))
                .into_iter()
                .flatten()
                .flatten()
            {
                if let Some(key) = kept(folder, &file.file_name().to_string_lossy()) {
                    all.insert(key, file.path());
                }
            }
        }
        all.retain(|(game, i), _| *i != PLACE || !self.place_is_old(Path::new(game)));
        all
    }

    pub fn has_saves(&self) -> bool {
        !self.keepsakes().is_empty()
    }

    /// Put the saves, states, places and cheats of all games in
    /// [`Self::export_file`]. Returns how many games there are.
    pub fn export(&self) -> std::io::Result<usize> {
        let files = self.keepsakes();
        let out = std::fs::File::create(self.export_file())?;
        let mut zip = Writer::new(BufWriter::new(out));
        for ((game, i), path) in &files {
            let (dir, ext) = KEPT[*i];
            zip.add(&format!("{dir}/{game}.{ext}"), &std::fs::read(path)?)?;
        }
        zip.finish()?.into_inner()?.sync_all()?;
        let games: BTreeSet<&String> = files.keys().map(|(game, _)| game).collect();
        Ok(games.len())
    }

    /// Take back what [`Self::export`] wrote. All of `file` is checked before
    /// anything changes. A save that is replaced goes where the ones that
    /// states replace go. Returns how many games there are.
    pub fn import(&self, file: &Path) -> Result<usize, String> {
        let zip = std::fs::read(file).map_err(|e| e.to_string())?;
        let mut files = BTreeMap::new();
        for entry in romzip::entries(&zip)? {
            let entry = entry?;
            // Someone may have packed them again, in a folder of their own.
            let Ok(name) = std::str::from_utf8(entry.name) else {
                continue;
            };
            let mut parts = name.rsplit('/');
            let (file, folder) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let Some(key) = kept(folder, file) else {
                continue;
            };
            if entry.size > MAX_KEPT {
                return Err(format!("{file} is too large"));
            }
            files.insert(key, entry.read()?);
        }
        if files.is_empty() {
            return Err("no ezds saves in it".into());
        }
        let games: BTreeSet<String> = files.keys().map(|(game, _)| game.clone()).collect();
        for game in &games {
            self.import_game(game, &mut files)
                .map_err(|e| format!("stopped at {game}: {e}"))?;
        }
        Ok(games.len())
    }

    fn import_game(
        &self,
        game: &str,
        files: &mut BTreeMap<(String, usize), Vec<u8>>,
    ) -> std::io::Result<()> {
        let path = |i: usize| {
            let (dir, ext) = KEPT[i];
            self.root.join(dir).join(format!("{game}.{ext}"))
        };
        let mut take = |i: usize| files.remove(&(game.to_string(), i));
        let mut new: [Option<Vec<u8>>; KEPT.len()] = std::array::from_fn(&mut take);
        if let Some(save) = &new[SAVE]
            && let Ok(old) = std::fs::read(path(SAVE))
        {
            if old == *save {
                // Nor does it become newer than the place kept.
                new[SAVE] = None;
            } else {
                new[REPLACED] = None;
                write_file(&path(REPLACED), &old)?;
            }
        }
        if new[SAVE].is_some() && new[PLACE].is_none() {
            // The place kept here belongs to the other save.
            match std::fs::remove_file(path(PLACE)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        for (i, data) in new.iter().enumerate() {
            if let Some(data) = data {
                write_file(&path(i), data)?;
            }
        }
        Ok(())
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("ezds.conf")
    }

    /// The ROMs in the library, most recently played first.
    pub fn library(&self) -> Vec<PathBuf> {
        let Ok(dir) = std::fs::read_dir(self.roms()) else {
            return Vec::new();
        };
        let mut roms: Vec<(std::time::SystemTime, PathBuf)> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_none_or(|e| e != "part"))
            .map(|p| {
                (
                    std::fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH),
                    p,
                )
            })
            .collect();
        roms.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        roms.into_iter().map(|(_, p)| p).collect()
    }

    /// Mark `rom` as just played (library order).
    pub fn touch(&self, rom: &Path) {
        if let Ok(f) = std::fs::File::options().append(true).open(rom) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    }

    pub fn load_settings(&self) -> Settings {
        std::fs::read_to_string(self.settings_path())
            .map(|s| Settings::parse(&s))
            .unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        write_file(&self.settings_path(), s.to_text().as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The game last played, started again on launch.
    pub rom: Option<PathBuf>,
    pub filter: Filter,
    /// How many times finer the graphics chip draws 3D, 0 for not at all.
    pub accel: u32,
    pub sound: bool,
    /// How the screens share a wide display.
    pub view: View,
    /// The "How to play" card has been shown once.
    pub tips_seen: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            rom: None,
            filter: Filter::Nearest,
            accel: 0,
            sound: true,
            view: View::default(),
            tips_seen: false,
        }
    }
}

impl Settings {
    fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "rom" if !v.trim().is_empty() => s.rom = Some(PathBuf::from(v.trim())),
                "filter" => s.filter = Filter::from_name(v.trim()).unwrap_or(s.filter),
                "acceleration" => {
                    let n = v.trim().parse().ok();
                    s.accel = n.filter(|n| SCALES.contains(n)).unwrap_or(0)
                }
                "view" => s.view = View::from_name(v.trim()).unwrap_or(s.view),
                "sound" => s.sound = v.trim() != "0",
                "tips_seen" => s.tips_seen = v.trim() == "1",
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        let rom = self
            .rom
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        format!(
            "rom={rom}\nfilter={}\nacceleration={}\nview={}\nsound={}\ntips_seen={}\n",
            self.filter.name(),
            self.accel,
            self.view.name(),
            u8::from(self.sound),
            u8::from(self.tips_seen)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_ignore_junk() {
        let s = Settings {
            rom: Some("/data/roms/game.nds".into()),
            filter: Filter::Crt,
            accel: 2,
            sound: false,
            view: View::Stacked,
            tips_seen: true,
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(
            Settings::parse("filter=nonsense\nacceleration=3\nwhat\n"),
            Settings::default()
        );
    }

    /// A store with these files, and its folder.
    fn store_of(name: &str, files: &[(&str, &[u8])]) -> Store {
        let dir =
            std::env::temp_dir().join(format!("ezds-store-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, data) in files {
            write_file(&dir.join(file), data).unwrap();
        }
        Store::new(dir)
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = Writer::new(vec![]);
        for (name, data) in files {
            zip.add(name, data).unwrap();
        }
        zip.finish().unwrap()
    }

    #[test]
    fn exported_files_come_back_and_nothing_else_does() {
        let from = store_of(
            "from",
            &[
                ("saves/a b.nds.sav", b"1"),
                ("saves/a b.nds.sav.replaced", b"2"),
                ("saves/a b.nds.sav.old1", b"junk"),
                ("states/Pokémon.zip.state", b"3"),
                ("states/Pokémon.zip.resume", b"4"),
                ("cheats/c.nds.txt", b"5"),
                ("roms/a b.nds", b"a game"),
                ("ezds.conf", b"settings"),
            ],
        );
        assert_eq!(from.export().unwrap(), 3);
        let to = store_of("to", &[]);
        assert!(!to.has_saves());
        assert_eq!(to.import(&from.export_file()).unwrap(), 3);
        assert!(to.has_saves());
        for (file, data) in [
            ("saves/a b.nds.sav", b"1"),
            ("saves/a b.nds.sav.replaced", b"2"),
            ("states/Pokémon.zip.state", b"3"),
            ("states/Pokémon.zip.resume", b"4"),
            ("cheats/c.nds.txt", b"5"),
        ] {
            assert_eq!(std::fs::read(to.root.join(file)).unwrap(), data, "{file}");
        }
        assert!(!to.root.join("saves/a b.nds.sav.old1").exists());
        assert!(!to.root.join("roms").exists() && !to.root.join("ezds.conf").exists());
        for store in [from, to] {
            std::fs::remove_dir_all(store.root).unwrap();
        }
    }

    #[test]
    fn a_bad_file_of_saves_changes_nothing() {
        let store = store_of("bad", &[("saves/a.nds.sav", b"mine")]);
        let file = store.root.join("import.zip");
        let good = zip_of(&[("saves/a.nds.sav", b"other"), ("saves/b.nds.sav", b"hello")]);
        // The second file is damaged, or the end is missing.
        let mut flipped = good.clone();
        let at = good.windows(5).position(|w| w == b"hello").unwrap();
        flipped[at] ^= 1;
        let outside = zip_of(&[
            ("saves/../../evil.sav", b"x"),
            ("saves/..", b"x"),
            ("saves/.sav", b"x"),
            ("saves/a\\b.sav", b"x"),
            ("states/a.nds.sav", b"x"),
            ("a.nds.sav", b"x"),
        ]);
        for bad in [&flipped[..], &good[..good.len() - 30], b"", b"no zip"] {
            std::fs::write(&file, bad).unwrap();
            assert!(store.import(&file).is_err());
        }
        std::fs::write(&file, outside).unwrap();
        assert!(store.import(&file).unwrap_err().contains("no ezds saves"));
        assert_eq!(
            std::fs::read(store.save(Path::new("a.nds"))).unwrap(),
            b"mine"
        );
        assert!(!store.root.join("saves/b.nds.sav").exists());
        // Packed again, inside another folder.
        std::fs::write(&file, zip_of(&[("my saves/saves/a.nds.sav", b"other")])).unwrap();
        assert_eq!(store.import(&file), Ok(1));
        assert_eq!(
            std::fs::read(store.replaced(Path::new("a.nds"))).unwrap(),
            b"mine"
        );
        std::fs::remove_dir_all(store.root).unwrap();
    }

    #[test]
    fn files_are_named_after_the_rom() {
        let store = Store::new("/data".into());
        let rom = Path::new("/data/roms/Super Game (USA).nds");
        assert_eq!(
            store.save(rom),
            Path::new("/data/saves/Super Game (USA).nds.sav")
        );
        assert_eq!(
            store.resume(rom),
            Path::new("/data/states/Super Game (USA).nds.resume")
        );
    }
}
