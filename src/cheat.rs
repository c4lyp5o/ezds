//! Cheat codes: Action Replay DS, pairs of eight hex digits
//! (`02001234 00000063`). [`Cheats`] is one game's list, kept as a text file,
//! one per line, with `+` between the pairs of a longer cheat:
//!
//! ```text
//! [x] 02001234:00000063 Infinite lives
//! [ ] 94000130:FFFB0000+12001234:00000063+D2000000:00000000 Lives on Select
//! ```
//!
//! The first digit is what to do: 0, 1 and 2 write a word, a halfword or a
//! byte. 3 to 6 compare a word and 7 to A a halfword; what follows only counts
//! if that held, until D0 or D2. B loads an offset that is added to addresses,
//! C repeats up to D1 or D2, D works with the offset and one value, E writes
//! the lines after it and F copies memory. They run before every frame.

/// One pair of numbers.
pub type Code = (u32, u32);

/// The console's memory, as far as cheats need it. Addresses are aligned.
pub trait Memory {
    fn read(&mut self, a: u32, bytes: u32) -> u32;
    fn write(&mut self, a: u32, bytes: u32, v: u32);
}

/// Steps one cheat may take in a frame, so that a wrong one cannot hang.
const STEPS: u32 = 1 << 18;

/// Run one cheat.
pub fn apply(codes: &[Code], m: &mut impl Memory) {
    let (mut offset, mut value) = (0u32, 0u32);
    // Whether each condition around this place held.
    let mut held: Vec<bool> = Vec::new();
    // Where to go back to, how often, and the conditions there.
    let mut again: Option<(usize, u32, Vec<bool>)> = None;
    let (mut i, mut steps) = (0, 0);
    while let Some(&(x, y)) = codes.get(i) {
        i += 1;
        steps += 1;
        if steps > STEPS {
            return;
        }
        let (kind, a) = (x >> 28, x & 0x0fff_ffff);
        let on = held.iter().all(|&h| h);
        match kind {
            0..=2 if on => {
                let bytes = 4 >> kind;
                m.write(at(a.wrapping_add(offset), bytes), bytes, y);
            }
            3..=10 => {
                // An address of 0 means the offset.
                let a = if a == 0 { offset } else { a };
                let holds = on && {
                    let (there, want) = if kind < 7 {
                        (m.read(at(a, 4), 4), y)
                    } else {
                        (m.read(at(a, 2), 2) & !(y >> 16), y & 0xffff)
                    };
                    match (kind - 3) % 4 {
                        0 => want > there,
                        1 => want < there,
                        2 => want == there,
                        _ => want != there,
                    }
                };
                held.push(holds);
            }
            11 if on => offset = m.read(at(a.wrapping_add(offset), 4), 4),
            12 if on => again = Some((i, y, held.clone())),
            13 => match x >> 24 & 15 {
                0 => drop(held.pop()),
                end @ (1 | 2) => match &mut again {
                    Some((start, left, around)) if *left > 0 => {
                        *left -= 1;
                        i = *start;
                        held.clone_from(around);
                    }
                    _ => {
                        again = None;
                        if end == 2 {
                            held.clear();
                            (offset, value) = (0, 0);
                        }
                    }
                },
                _ if !on => {}
                3 => offset = y,
                4 => value = value.wrapping_add(y),
                5 => value = y,
                n @ 6..=8 => {
                    let bytes = 4 >> (n - 6);
                    m.write(at(y.wrapping_add(offset), bytes), bytes, value);
                    offset = offset.wrapping_add(bytes);
                }
                n @ 9..=11 => {
                    let bytes = 4 >> (n - 9);
                    value = m.read(at(y.wrapping_add(offset), bytes), bytes);
                }
                _ => offset = offset.wrapping_add(y),
            },
            14 => {
                // The bytes are in the lines that follow.
                let lines = y.div_ceil(8) as usize;
                let data = codes[i..].iter().take(lines);
                if on {
                    let bytes = data.flat_map(|&(x, y)| [x, y]).flat_map(u32::to_le_bytes);
                    for (n, byte) in (0..y).zip(bytes) {
                        let to = a.wrapping_add(offset).wrapping_add(n);
                        m.write(at(to, 1), 1, byte.into());
                    }
                }
                i = i.saturating_add(lines);
            }
            15 if on => {
                for n in 0..y {
                    steps += 1;
                    if steps > STEPS {
                        return;
                    }
                    let byte = m.read(at(offset.wrapping_add(n), 1), 1);
                    m.write(at(a.wrapping_add(n), 1), 1, byte);
                }
            }
            _ => {}
        }
    }
}

fn at(a: u32, bytes: u32) -> u32 {
    a & 0x0fff_ffff & !(bytes - 1)
}

/// What a line of the cheat file is: either a real cheat or a remark/typo
/// that stays in the file as-is.
#[derive(Clone, Debug, PartialEq)]
struct Cheat {
    on: bool,
    code: String,
    name: String,
    codes: Vec<Code>,
}

impl Cheat {
    fn read(line: &str) -> Cheat {
        let line = line.trim();
        let (on, text) = match line.strip_prefix("[ ]") {
            Some(text) => (false, text),
            None => (true, line.strip_prefix("[x]").unwrap_or(line)),
        };
        let (code, name) = split(text);
        match read_codes(code) {
            Some((code, codes)) => Cheat {
                on,
                code,
                name: name.trim().into(),
                codes,
            },
            None => Cheat {
                on: false,
                code: String::new(),
                name: line.into(),
                codes: Vec::new(),
            },
        }
    }

    fn line(&self) -> String {
        if self.codes.is_empty() {
            return self.name.clone();
        }
        format!(
            "[{}] {} {}",
            if self.on { 'x' } else { ' ' },
            self.code,
            self.name
        )
        .trim_end()
        .into()
    }

    fn label(&self) -> String {
        match (self.codes.is_empty(), self.name.is_empty()) {
            (false, true) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.code),
            (false, false) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.name),
            (true, _) => format!("    {}", self.name),
        }
    }
}

/// What a text that is no code gets told.
pub const NOT_A_CODE: &str = "Not a code. They look like 02001234 00000063";

/// The code a line starts with, and its name after that.
fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    let hex = |s: &str| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let word = |from: usize| {
        let start = from + line[from..].len() - line[from..].trim_start().len();
        let len = line[start..].find(char::is_whitespace);
        (start, len.map_or(line.len(), |n| start + n))
    };
    let mut end = word(0).1;
    // Lists print a code as pairs of words.
    if hex(&line[..end]) {
        let mut last = 0;
        let mut pairs = 0;
        loop {
            let a = word(last);
            let b = word(a.1);
            if !hex(&line[a.0..a.1]) || !hex(&line[b.0..b.1]) {
                break;
            }
            last = b.1;
            pairs += 1;
        }
        if pairs > 0 {
            end = last;
        }
    }
    (&line[..end], line[end..].trim())
}

/// What choosing an item of the cheat menu did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The list changed: write it, and give the machine its codes.
    Changed,
    /// Ask for a new code.
    Add,
    Nothing,
}

/// The cheats of one game, and the menu that shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cheats {
    list: Vec<Cheat>,
    /// The menu asks which one to remove.
    removing: bool,
}

impl Cheats {
    /// Read a cheat file: one per line, `[x] 02001234:00000063 Infinite lives`, with
    /// `[ ]` for one that is off.
    pub fn from_text(text: &str) -> Cheats {
        let lines = text.lines().filter(|l| !l.trim().is_empty());
        Cheats {
            list: lines.map(Cheat::read).collect(),
            removing: false,
        }
    }

    pub fn to_text(&self) -> String {
        self.list.iter().map(|c| c.line() + "\n").collect()
    }

    /// The cheats that are on, each a list of codes.
    pub fn codes(&self) -> Vec<Vec<Code>> {
        let on = self.list.iter().filter(|c| c.on && !c.codes.is_empty());
        on.map(|c| c.codes.clone()).collect()
    }

    /// Add what was typed on one line: a code, then its name if it has one.
    pub fn add_line(&mut self, line: &str) -> Result<(), String> {
        let (code, name) = split(line);
        self.add(code, name)
    }

    /// Add one, switched on.
    pub fn add(&mut self, code: &str, name: &str) -> Result<(), String> {
        let (code, codes) = read_codes(code).ok_or(NOT_A_CODE)?;
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.list.push(Cheat {
            on: true,
            code,
            name,
            codes,
        });
        Ok(())
    }

    /// Open the menu: its cheats, then what can be done.
    pub fn open(&mut self) {
        self.removing = false;
    }

    pub fn title(&self) -> &'static str {
        if self.removing {
            "Remove which?"
        } else {
            "Cheats"
        }
    }

    pub fn items(&self) -> Vec<String> {
        let mut items: Vec<String> = self.list.iter().map(Cheat::label).collect();
        if !self.removing {
            items.push("Add a code...".into());
            if !self.list.is_empty() {
                items.push("Remove a code...".into());
            }
        }
        items
    }

    /// Item `i` of [`Cheats::items`] was chosen.
    pub fn choose(&mut self, i: usize) -> Choice {
        let n = self.list.len();
        if self.removing {
            self.removing = false;
            if i < n {
                self.list.remove(i);
                return Choice::Changed;
            }
        } else if let Some(c) = self.list.get_mut(i) {
            if !c.codes.is_empty() {
                c.on = !c.on;
                return Choice::Changed;
            }
        } else if i == n {
            return Choice::Add;
        } else {
            self.removing = true;
        }
        Choice::Nothing
    }

    /// Back: true when it only left the question which one to remove.
    pub fn back(&mut self) -> bool {
        std::mem::take(&mut self.removing)
    }
}

/// Read the pairs of a cheat, with anything between them: the one word that
/// the file keeps, and the numbers.
fn read_codes(text: &str) -> Option<(String, Vec<Code>)> {
    let skip = |c: &char| !c.is_whitespace() && !"+,:-".contains(*c);
    let packed: String = text.chars().filter(skip).collect();
    if packed.is_empty()
        || !packed.bytes().all(|b| b.is_ascii_hexdigit())
        || !packed.len().is_multiple_of(16)
    {
        return None;
    }
    let packed = packed.to_ascii_uppercase();
    let number = |s: &[u8]| u32::from_str_radix(std::str::from_utf8(s).ok()?, 16).ok();
    let mut codes: Vec<Code> = Vec::new();
    for pair in packed.as_bytes().as_chunks::<16>().0 {
        codes.push((number(&pair[..8])?, number(&pair[8..])?));
    }
    let mut i = 0;
    while let Some(&(x, y)) = codes.get(i) {
        i += 1;
        match x >> 24 {
            // Kinds that only other cheat devices have.
            0xc1..=0xcf | 0xdd..=0xdf => return None,
            0xe0..=0xef => i = i.checked_add(y.div_ceil(8) as usize)?,
            _ => {}
        }
    }
    if i > codes.len() {
        return None; // lines are missing
    }
    let words: Vec<_> = codes
        .iter()
        .map(|(x, y)| format!("{x:08X}:{y:08X}"))
        .collect();
    Some((words.join("+"), codes))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram([u8; 64]);
    impl Memory for Ram {
        fn read(&mut self, a: u32, bytes: u32) -> u32 {
            (0..bytes).fold(0, |v, i| v | u32::from(self.0[(a + i) as usize]) << (8 * i))
        }
        fn write(&mut self, a: u32, bytes: u32, v: u32) {
            for i in 0..bytes {
                self.0[(a + i) as usize] = (v >> (8 * i)) as u8;
            }
        }
    }

    /// Memory that counts up from 0, after a cheat.
    fn run(text: &str) -> [u8; 64] {
        let mut ram = Ram(std::array::from_fn(|i| i as u8));
        apply(&read_codes(text).expect(text).1, &mut ram);
        ram.0
    }

    #[test]
    fn plain_codes_write_words_halfwords_and_bytes() {
        let ram = run("00000004 11223344 10000008 0000AABB 2000000B 000000CC");
        assert_eq!(
            ram[3..13],
            [3, 0x44, 0x33, 0x22, 0x11, 0xbb, 0xaa, 10, 0xcc, 12]
        );
    }

    #[test]
    fn conditions_guard_what_follows_until_they_end() {
        // The word at 0 is 03020100, the halfword at 2 is 0302.
        for (condition, holds) in [
            ("30000000 03020101", false), // 0 means the offset, also 0: greater
            ("30000004 07060505", true),
            ("30000004 07060504", false),
            ("40000004 07060503", true),
            ("50000004 07060504", true),
            ("60000004 07060504", false),
            ("70000002 00000303", true),
            ("80000002 00000301", true),
            ("90000002 00000302", true),
            ("90000002 FF000002", true), // the mask hides the upper half
            ("A0000002 00000302", false),
        ] {
            let ram = run(&format!(
                "{condition} 20000010 000000FF D0000000 00000000 20000011 000000EE"
            ));
            let holds = holds || condition.starts_with("30000000");
            assert_eq!(
                ram[16..18],
                [if holds { 0xff } else { 16 }, 0xee],
                "{condition}"
            );
        }
        // One inside another: the outer one still counts.
        let ram = run(
            "50000004 00000000 50000008 0B0A0908 20000010 000000FF D0000000 00000000 20000011 000000FF D2000000 00000000 20000012 000000FF",
        );
        assert_eq!(ram[16..19], [16, 17, 0xff]);
    }

    #[test]
    fn offsets_loops_and_the_value() {
        // Three times: the value, one more each time, to every fourth byte.
        let ram = run(
            "D3000000 00000010 D5000000 00000007 C0000000 00000002 D8000000 00000000 DC000000 00000003 D4000000 00000001 D1000000 00000000 D2000000 00000000 20000001 000000FF",
        );
        assert_eq!(ram[16..26], [7, 17, 18, 19, 8, 21, 22, 23, 9, 25]);
        assert_eq!(ram[1], 0xff, "the offset is gone");
        // A pointer: the byte 2 after the address kept at 4 (made to be 20).
        let ram = run("00000004 00000020 B0000004 00000000 20000002 000000AA D2000000 00000000");
        assert_eq!(ram[0x22], 0xaa);
        // Load, add, store.
        let ram = run("DB000000 00000005 D4000000 00000010 D7000000 00000020");
        assert_eq!(ram[0x20..0x22], [0x15, 0]);
    }

    #[test]
    fn lines_of_data_and_copies() {
        let ram = run("E0000010 00000006 04030201 00000605 20000000 000000EE");
        assert_eq!((ram[0], &ram[16..23]), (0xee, &[1, 2, 3, 4, 5, 6, 22][..]));
        // Skipped along with their data.
        let ram = run("50000000 00000000 E0000010 00000006 20000001 000000FF D0000000 00000000");
        assert_eq!(ram[..24], run("D0000000 00000000")[..24]);
        let ram = run("D3000000 00000004 F0000020 00000003");
        assert_eq!(ram[0x20..0x24], [4, 5, 6, 0x23]);
    }

    #[test]
    fn a_wrong_loop_ends() {
        run("C0000000 FFFFFFFF D1000000 00000000");
        run("F0000000 0000003F");
    }

    #[test]
    fn bad_codes_are_rejected() {
        for bad in [
            "",
            "02001234",
            "02001234 0063",
            "02001234 0000006X",
            "C5000000 00000000",
            "E2001234 00000008",
            "Lives",
        ] {
            assert!(read_codes(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_file_keeps_every_line() {
        let text = "# from a list\n[x] 02001234:00000063 Infinite lives\n[ ] 94000130:FFFB0000+12001234:00000063\n0102 12 typo\n";
        let list = Cheats::from_text(text);
        assert_eq!(list.to_text(), text);
        assert_eq!(list.codes(), [vec![(0x0200_1234, 0x63)]]);
        let list = Cheats::from_text("\n0200123a 00000063 d2000000 00000000\tMore lives\r\n");
        assert_eq!(
            list.to_text(),
            "[x] 0200123A:00000063+D2000000:00000000 More lives\n"
        );
    }

    #[test]
    fn the_menu_switches_adds_and_removes() {
        let mut c = Cheats::default();
        assert_eq!(c.items(), ["Add a code..."]);
        assert_eq!(c.choose(0), Choice::Add);
        assert!(c.add_line("0200123").is_err());
        c.add_line("02001234 00000063  Always\n99").unwrap();
        c.add_line("22001234:00000001").unwrap();
        assert_eq!(
            c.items(),
            [
                "[x] Always 99",
                "[x] 22001234:00000001",
                "Add a code...",
                "Remove a code..."
            ]
        );
        assert_eq!(c.choose(0), Choice::Changed);
        assert_eq!(c.codes(), [vec![(0x2200_1234, 1)]]);
        assert_eq!(c.choose(3), Choice::Nothing);
        assert_eq!((c.title(), c.items().len()), ("Remove which?", 2));
        assert!(c.back() && !c.back());
        c.choose(3);
        assert_eq!(c.choose(1), Choice::Changed);
        assert_eq!(c.to_text(), "[ ] 02001234:00000063 Always 99\n");
    }
}
