//! Names for files out of names that others chose: a user or a server can be called anything.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{fs, io};

/// The longest name, so that a number and an extension still fit where 255 bytes or 260 characters of path are the limit.
const MAX_CHARS: usize = 60;
const MAX_BYTES: usize = 180;

/// How many files with the same name one folder gets.
const MAX_SAME: usize = 1000;

/// The names Windows keeps for devices, whatever follows them after a dot.
const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

/// `name` as a part of a file name that every system accepts and that cannot point elsewhere.
pub fn safe(name: &str) -> String {
    let mut safe = String::new();
    for c in name.chars().filter(|c| !is_invisible(*c)).take(MAX_CHARS) {
        let c = if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c };
        if safe.len() + c.len_utf8() > MAX_BYTES {
            break;
        }
        safe.push(c);
    }
    // Windows drops these at the end, and a dot in front hides a file elsewhere.
    let trimmed = safe.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        "Unnamed".to_string()
    } else if is_device(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Control characters, and those that show nothing or change the direction of what follows.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}')
}

fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |prefix| stem.strip_prefix(prefix).is_some_and(|rest| matches!(rest, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    DEVICES.contains(&stem.as_str()) || numbered("COM") || numbered("LPT")
}

/// The files of one recording: each name once, on any system, and never one that is there already.
#[derive(Debug)]
pub struct Folder {
    path: PathBuf,
    /// In lower case, since some systems do not tell the difference.
    taken: HashSet<String>,
}

impl Folder {
    pub fn new(path: PathBuf) -> Self {
        Self { path, taken: HashSet::new() }
    }

    /// Makes a new folder with a name like `name` in `parent`, which is made too if it has to be.
    pub fn create(parent: &Path, name: &str) -> io::Result<Self> {
        fs::create_dir_all(parent)?;
        for name in candidates(name) {
            let path = parent.join(name);
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self::new(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Makes a new file with a name like `name`, which must be [`safe`].
    pub fn create_file(&mut self, name: &str, extension: &str) -> io::Result<(fs::File, PathBuf)> {
        for name in candidates(name) {
            if self.taken.contains(&name.to_lowercase()) {
                continue;
            }
            let path = self.path.join(format!("{name}.{extension}"));
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    self.taken.insert(name.to_lowercase());
                    return Ok((file, path));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    self.taken.insert(name.to_lowercase());
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

/// `name`, then `name (1)` and so on.
fn candidates(name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(name.to_string()).chain((1..MAX_SAME).map(move |number| format!("{name} ({number})")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_stay_as_they_are() {
        for name in ["Anna", "Anna Rossi", "東京", "Zoë 🎧", "a.b", "Console", "COM10", "(x) [y]"] {
            assert_eq!(safe(name), name);
        }
    }

    #[test]
    fn hostile_names_become_harmless() {
        for (name, expected) in [
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..", "Unnamed"),
            ("", "Unnamed"),
            (" \t ", "Unnamed"),
            (".bashrc", "bashrc"),
            ("C:\\Windows\\x", "C__Windows_x"),
            ("a\0b\nc", "abc"),
            ("a<b>c\"d|e?f*g", "a_b_c_d_e_f_g"),
            ("gpj.\u{202e}exe", "gpj.exe"),
            ("Anna. . ", "Anna"),
            ("nul", "_nul"),
            ("Con.txt", "_Con.txt"),
            ("LPT1", "_LPT1"),
            ("com¹ .x", "_com¹ .x"),
        ] {
            assert_eq!(safe(name), expected, "{name:?}");
        }
    }

    #[test]
    fn long_names_are_cut_between_characters() {
        assert_eq!(safe(&"a".repeat(500)).len(), MAX_CHARS);
        let wide = safe(&"🎧".repeat(500));
        assert!(wide.len() <= MAX_BYTES && wide.chars().all(|c| c == '🎧'));
    }

    #[test]
    fn nothing_is_overwritten_and_names_differ_in_more_than_case() {
        let parent = tempdir();
        let mut folder = Folder::create(&parent.join("new/deeper"), "Talk").expect("made with its parents");
        let again = Folder::create(&parent.join("new/deeper"), "Talk").expect("beside the first");
        assert_eq!(again.path().file_name().unwrap(), "Talk (1)");
        fs::write(folder.path().join("Anna.wav"), "mine").unwrap();
        let mut name = |name| folder.create_file(name, "wav").unwrap().1.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!([name("Anna"), name("ANNA (1)"), name("anna"), name("Bob")], ["Anna (1).wav", "ANNA (1) (1).wav", "anna (2).wav", "Bob.wav"]);
        assert_eq!(fs::read_to_string(folder.path().join("Anna.wav")).unwrap(), "mine");
        fs::remove_dir_all(parent).unwrap();
    }

    fn tempdir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("rumble-names-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }
}
