//! For tests: what a terminal with kitty's graphics protocol makes of what it is written, as
//! far as pictures go. It refuses what the protocol does not allow.

use std::collections::{BTreeMap, HashMap};

/// What the terminal has of one picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// How long each frame is shown, in milliseconds. One frame: it stands still.
    pub gaps: Vec<u32>,
    pub playing: bool,
    /// The width and height of its data in pixels, and of the cells it was placed in.
    pub pixels: [Option<u32>; 2],
    pub cells: [Option<u32>; 2],
}

#[derive(Default)]
pub struct KittyModel {
    pub pictures: BTreeMap<u32, Shown>,
    /// More data of a picture's first (`T`) or a later frame (`f`) is to come.
    open: Option<&'static str>,
    /// Every command that was not the rest of some data: what was done, and to which one.
    told: Vec<String>,
}

impl KittyModel {
    /// Takes what is written, sequences whole.
    pub fn take(&mut self, bytes: &[u8]) {
        let mut rest = std::str::from_utf8(bytes).unwrap();
        while let Some(at) = rest.find("\x1b_G") {
            let command = &rest[at + 3..];
            let end = command
                .find("\x1b\\")
                .expect("a sequence is cut off in the middle");
            self.command(&command[..end]);
            rest = &command[end + 2..];
        }
    }

    /// What the terminal was told since the last call.
    pub fn told(&mut self) -> Vec<String> {
        std::mem::take(&mut self.told)
    }

    /// The pictures that play.
    pub fn playing(&self) -> Vec<u32> {
        let playing = self.pictures.iter().filter(|(_, picture)| picture.playing);
        playing.map(|(id, _)| *id).collect()
    }

    /// Whether the data of a picture is not complete.
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn command(&mut self, command: &str) {
        let (head, data) = command.split_once(';').unwrap_or((command, ""));
        assert!(data.len() <= 4096, "{} characters at once", data.len());
        let keys: HashMap<&str, &str> = head
            .split(',')
            .map(|key| key.split_once('=').unwrap())
            .collect();
        let number = |key: &str| keys.get(key).map(|value| value.parse::<u32>().unwrap());
        assert_eq!(number("q"), Some(2), "the terminal would answer: {head}");
        let more = number("m") == Some(1);
        if let Some(what) = self.open {
            assert!(
                number("i").is_none() && *keys.get("a").unwrap_or(&what) == what,
                "in the middle of a picture's data: {head}"
            );
            if what == "f" {
                assert_eq!(keys.get("a"), Some(&"f"), "{head}");
            }
            if !more {
                self.open = None;
            }
            return;
        }
        if head == "a=f,q=2,m=0" && data.is_empty() {
            // The end of a frame that was not begun: refused, and nothing said.
            return;
        }
        let id = number("i").unwrap_or_else(|| panic!("of no picture: {head}"));
        let what = match keys["a"] {
            "T" => {
                assert_eq!(number("U"), Some(1), "{head}");
                self.open = more.then_some("T");
                let picture = Shown {
                    gaps: vec![0],
                    playing: false,
                    pixels: [number("s"), number("v")],
                    cells: [number("c"), number("r")],
                };
                assert!(self.pictures.insert(id, picture).is_none(), "sent twice");
                format!("show {id}")
            }
            "f" => {
                self.open = more.then_some("f");
                let gap = number("z").unwrap();
                let picture = self.pictures.get_mut(&id).expect("a frame of no picture");
                picture.gaps.push(gap);
                // Another size would be a part of the picture.
                if picture.pixels != [None; 2] {
                    assert_eq!(picture.pixels, [number("s"), number("v")], "{head}");
                }
                format!("frame {id}")
            }
            "a" => {
                let picture = self.pictures.get_mut(&id).expect("no such picture");
                if let Some(frame) = number("r") {
                    picture.gaps[frame as usize - 1] = number("z").unwrap();
                    format!("gap {id}")
                } else {
                    match number("s") {
                        Some(1) => {
                            picture.playing = false;
                            format!("stop {id}")
                        }
                        Some(3) => {
                            // Over and over.
                            assert_eq!(number("v"), Some(1), "{head}");
                            picture.playing = true;
                            format!("play {id}")
                        }
                        other => panic!("{other:?}: {head}"),
                    }
                }
            }
            "d" => {
                // With its data, not only from the screen.
                assert_eq!(keys["d"], "I", "{head}");
                self.pictures.remove(&id);
                format!("free {id}")
            }
            _ => panic!("{head}"),
        };
        self.told.push(what);
    }
}
