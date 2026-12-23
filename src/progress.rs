use std::io::{self, IsTerminal};
use std::sync::Mutex;

/// `again` isn't shown, since it goes along with the old version.
const VERSIONS: [&str; 2] = ["old", "new"];

/// `None` if nobody would see it.
static LINE: Mutex<Option<Line>> = Mutex::new(None);

struct Line {
    start: &'static str,
    /// What each of the versions is doing.
    doing: [String; 2],
    /// How long the text was that's there now.
    width: usize,
}

/// A line that says how far a check is, until this is dropped. Only in a terminal, since an AI or a
/// file has no use for it.
pub struct Progress;

impl Progress {
    /// `start` is what the line starts with.
    pub fn new(start: &'static str) -> Self {
        let mut line = LINE.lock().unwrap();
        let width = line.take().map_or(0, |line| line.width);
        *line = io::stderr().is_terminal().then(|| Line {
            start,
            doing: Default::default(),
            width,
        });
        Self
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(mut line) = LINE.lock().unwrap().take() {
            line.print("");
        }
    }
}

pub fn show(version: &str, doing: &str) {
    let index = VERSIONS.iter().position(|name| *name == version);
    if let (Some(line), Some(index)) = (LINE.lock().unwrap().as_mut(), index) {
        line.doing[index] = doing.into();
        let [old, new] = &line.doing;
        line.print(&format!("{}old: {old}, new: {new}", line.start));
    }
}

impl Line {
    /// Goes back to the start, so that what's printed next replaces it. Older consoles on Windows
    /// don't know the code that clears a line, so spaces do that.
    fn print(&mut self, text: &str) {
        eprint!("{text:0$}\r", self.width);
        self.width = text.len();
    }
}
