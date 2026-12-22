use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::Result;

use crate::edits::{Followed, Lines};

// Commands of the Java Debug Wire Protocol, which every JVM with a debugger interface speaks:
// https://docs.oracle.com/en/java/javase/21/docs/specs/jdwp/jdwp-protocol.html
type Command = (u8, u8);
const RESUME_ALL: Command = (1, 9);
const METHODS: Command = (2, 5);
const LINE_TABLE: Command = (6, 1);
const RESUME_THREAD: Command = (11, 3);
const WATCH_FOR: Command = (15, 1);

const BREAKPOINT: u8 = 2;
const CLASS_LOADED: u8 = 8;
const JVM_STARTED: u8 = 90;

/// The numbers of the edited lines in a file, and the text of all its lines.
struct Source {
    edited: Vec<u32>,
    text: Vec<String>,
}

type Sources = BTreeMap<String, Source>;

/// Waits for JVMs to connect as their debugger, and puts a breakpoint that doesn't stop anything
/// on every edited line.
pub struct Listener {
    pub port: u16,
    followed: Arc<Mutex<Followed>>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Listener {
    pub fn start(project: &Path, edited: Lines) -> Result<Self> {
        let mut sources = Sources::new();
        for (file, lines) in edited {
            let text = fs::read(project.join(&file))?;
            let text = String::from_utf8_lossy(&text);
            let text = text.lines().map(|line| line.trim().to_string());
            let source = Source {
                edited: lines.into_keys().collect(),
                text: text.collect(),
            };
            sources.insert(file, source);
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let started = Self {
            port: listener.local_addr()?.port(),
            followed: Arc::default(),
            connections: Arc::default(),
        };
        let followed = Arc::clone(&started.followed);
        let connections = Arc::clone(&started.connections);
        let sources = Arc::new(sources);
        thread::spawn(move || {
            for jvm in listener.incoming().flatten() {
                let (sources, followed) = (Arc::clone(&sources), Arc::clone(&followed));
                // It ends in an error here when the JVM stops.
                let connection = thread::spawn(move || {
                    let _ = follow(jvm, &sources, &followed);
                });
                connections.lock().unwrap().push(connection);
            }
        });
        Ok(started)
    }

    /// Waits for the connections to end, so the app has to be stopped first.
    pub fn finish(self) -> Followed {
        let connections = std::mem::take(&mut *self.connections.lock().unwrap());
        for connection in connections {
            let _ = connection.join();
        }
        std::mem::take(&mut *self.followed.lock().unwrap())
    }
}

fn follow(mut jvm: TcpStream, sources: &Sources, followed: &Mutex<Followed>) -> io::Result<()> {
    const HANDSHAKE: &[u8] = b"JDWP-Handshake";
    jvm.set_nodelay(true)?;
    jvm.write_all(HANDSHAKE)?;
    jvm.read_exact(&mut [0; HANDSHAKE.len()])?;
    let mut jvm = Jvm {
        connection: jvm,
        next_id: 0,
        events: VecDeque::new(),
    };
    // By the number the JVM gives each request.
    let mut names = HashMap::new();
    let mut breakpoints = HashMap::new();
    loop {
        let event = jvm.next_event()?;
        let mut event = &event[..];
        let suspended = number::<1>(&mut event)?;
        let mut thread = 0;
        for _ in 0..number::<4>(&mut event)? {
            let kind = number::<1>(&mut event)? as u8;
            let request = number::<4>(&mut event)?;
            match kind {
                JVM_STARTED => {
                    thread = number::<8>(&mut event)?;
                    followed.lock().unwrap().started.insert("java");
                    let files: BTreeSet<_> = sources.keys().map(|file| split(file).1).collect();
                    for name in files {
                        names.insert(jvm.watch_for_class(name)?, name);
                    }
                }
                CLASS_LOADED => {
                    thread = number::<8>(&mut event)?;
                    number::<1>(&mut event)?;
                    let class = number::<8>(&mut event)?;
                    let signature = text(&mut event)?;
                    number::<4>(&mut event)?;
                    let name = names.get(&request).copied().unwrap_or_default();
                    for (file, source) in sources {
                        if !is_from(&signature, name, file) {
                            continue;
                        }
                        followed.lock().unwrap().loaded.insert(file.clone());
                        for (lines, breakpoint) in jvm.set_breakpoints(class, source)? {
                            let places: Vec<_> =
                                lines.iter().map(|line| (file.clone(), *line)).collect();
                            followed.lock().unwrap().code.extend(places.clone());
                            breakpoints.insert(breakpoint, places);
                        }
                    }
                }
                BREAKPOINT => {
                    // The thread and the place in the code, which the request already tells.
                    event = event.get(8 + 25..).ok_or(io::ErrorKind::UnexpectedEof)?;
                    if let Some(places) = breakpoints.get(&request) {
                        followed.lock().unwrap().ran.extend(places.clone());
                    }
                }
                _ => return Ok(()),
            }
        }
        match suspended {
            0 => {}
            1 => drop(jvm.ask(RESUME_THREAD, &thread.to_be_bytes())?),
            _ => drop(jvm.ask(RESUME_ALL, &[])?),
        }
    }
}

/// Whether `file` is the source of a class with this signature, such as `Lapp/notes/Notes$Page;`,
/// and the file name `name`. The JVM only knows the name.
fn is_from(signature: &str, name: &str, file: &str) -> bool {
    let (package, _) = split(signature.trim_start_matches('L'));
    let (folder, file_name) = split(file);
    let before = folder.strip_suffix(package);
    name == file_name
        && before
            .is_some_and(|before| package.is_empty() || before.is_empty() || before.ends_with('/'))
}

impl Source {
    /// The line to look out for, for an edited line. The class file only knows the first line of a
    /// long statement and the ones with a call in them. For annotations and the start of a method
    /// it's the first line inside.
    fn place(&self, line: u32, code: &BTreeSet<u32>) -> Option<u32> {
        let text = |line: u32| self.text.get(line as usize - 1).map_or("", String::as_str);
        let is_comment = |text: &str| {
            ["//", "/*", "*"]
                .iter()
                .any(|start| text.starts_with(start))
        };
        if code.contains(&line) {
            return Some(line);
        }
        if text(line).is_empty() || is_comment(text(line)) {
            return None;
        }
        let before = (1..line).rev();
        let mut same_statement = before.take_while(|line| !text(*line).ends_with([';', '{', '}']));
        if let Some(start) = same_statement.find(|line| code.contains(line)) {
            return Some(start);
        }
        if text(line).ends_with([';', '}']) {
            return None;
        }
        (line + 1..=self.text.len() as u32)
            .take_while(|line| code.contains(line) || !text(*line).ends_with(';'))
            .find(|line| code.contains(line))
    }
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

struct Jvm {
    connection: TcpStream,
    next_id: u32,
    /// Events that came while waiting for an answer.
    events: VecDeque<Vec<u8>>,
}

impl Jvm {
    /// Stops the thread that loads a class from this source file until its breakpoints are set.
    fn watch_for_class(&mut self, file: &str) -> io::Result<u64> {
        const SUSPEND_THREAD: u8 = 1;
        const SOURCE_FILE: u8 = 12;
        let mut request = vec![CLASS_LOADED, SUSPEND_THREAD, 0, 0, 0, 1, SOURCE_FILE];
        request.extend((file.len() as u32).to_be_bytes());
        request.extend(file.bytes());
        let answer = self.ask(WATCH_FOR, &request)?;
        number::<4>(&mut &answer[..])
    }

    /// Returns the numbers of the breakpoints and the edited lines each of them is for.
    fn set_breakpoints(&mut self, class: u64, source: &Source) -> io::Result<Vec<(Vec<u32>, u64)>> {
        const SUSPEND_NOTHING: u8 = 0;
        const PLACE: u8 = 7;
        const CLASS: u8 = 1;
        const TIMES: u8 = 1;
        let mut starts = Vec::new();
        let methods = self.ask(METHODS, &class.to_be_bytes())?;
        let mut methods = &methods[..];
        for _ in 0..number::<4>(&mut methods)? {
            let method = number::<8>(&mut methods)?;
            text(&mut methods)?;
            text(&mut methods)?;
            number::<4>(&mut methods)?;
            let method = [class.to_be_bytes(), method.to_be_bytes()].concat();
            let table = self.ask(LINE_TABLE, &method)?;
            let mut table = table.get(16..).unwrap_or_default();
            // Abstract methods have none.
            for _ in 0..number::<4>(&mut table).unwrap_or_default() {
                let position = number::<8>(&mut table)?;
                let line = number::<4>(&mut table)? as u32;
                starts.push((line, [&method[..], &position.to_be_bytes()].concat()));
            }
        }
        let code = starts.iter().map(|(line, _)| *line).collect();
        let mut edited = BTreeMap::<u32, Vec<u32>>::new();
        for line in &source.edited {
            if let Some(place) = source.place(*line, &code) {
                edited.entry(place).or_default().push(*line);
            }
        }
        let mut found = Vec::new();
        for (line, start) in starts {
            let Some(lines) = edited.get(&line) else {
                continue;
            };
            let mut request = vec![BREAKPOINT, SUSPEND_NOTHING, 0, 0, 0, 2, PLACE, CLASS];
            request.extend(start);
            request.extend([TIMES, 0, 0, 0, 1]);
            let answer = self.ask(WATCH_FOR, &request)?;
            found.push((lines.clone(), number::<4>(&mut &answer[..])?));
        }
        Ok(found)
    }

    /// The answer is empty if the JVM can't do it.
    fn ask(&mut self, (set, command): Command, data: &[u8]) -> io::Result<Vec<u8>> {
        self.next_id += 1;
        let length = data.len() as u32 + 11;
        let mut packet = [length.to_be_bytes(), self.next_id.to_be_bytes()].concat();
        packet.extend([0, set, command]);
        packet.extend(data);
        self.connection.write_all(&packet)?;
        loop {
            match self.read()? {
                (Some(id), answer) if id == self.next_id => return Ok(answer),
                (Some(_), _) => {}
                (None, event) => self.events.push_back(event),
            }
        }
    }

    fn next_event(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            if let (None, event) = self.read()? {
                return Ok(event);
            }
        }
    }

    /// The id is the one of the question for an answer, and `None` for an event.
    fn read(&mut self) -> io::Result<(Option<u32>, Vec<u8>)> {
        const ANSWER: u8 = 0x80;
        let mut header = [0; 11];
        self.connection.read_exact(&mut header)?;
        let mut start = &header[..];
        let (length, id) = (number::<4>(&mut start)?, number::<4>(&mut start)?);
        let length = length.checked_sub(11).ok_or(io::ErrorKind::InvalidData)?;
        let mut data = vec![0; length as usize];
        self.connection.read_exact(&mut data)?;
        Ok(((header[8] == ANSWER).then_some(id as u32), data))
    }
}

fn number<const BYTES: usize>(from: &mut &[u8]) -> io::Result<u64> {
    let mut bytes = [0; BYTES];
    from.read_exact(&mut bytes)?;
    let digits = bytes.iter();
    Ok(digits.fold(0, |number, byte| number << 8 | u64::from(*byte)))
}

fn text(from: &mut &[u8]) -> io::Result<String> {
    let mut bytes = vec![0; number::<4>(from)? as usize];
    from.read_exact(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_code_that_an_edited_line_belongs_to() {
        let text = "\
class Notes {
    @NotBlank
    private String title;

    @PreAuthorize(\"isAdmin()\")
    void delete(
            long id) {
        // Only the row
        jdbc.update(
                \"DELETE FROM notes \"
                        + \"WHERE id = ?\", id);
    }
}";
        let source = Source {
            edited: Vec::new(),
            text: text.lines().map(|line| line.trim().into()).collect(),
        };
        // The constructor, the statement and the end of the method.
        let code = [1, 9, 12].into();
        let places = (1..=13).map(|line| source.place(line, &code));
        assert_eq!(
            places.collect::<Vec<_>>(),
            [
                Some(1),
                None,
                None,
                None,
                Some(9),
                Some(9),
                Some(9),
                None,
                Some(9),
                Some(9),
                Some(9),
                Some(12),
                None
            ]
        );
    }

    #[test]
    fn finds_the_file_of_a_class() {
        let file = "src/main/java/app/notes/Notes.java";
        assert!(is_from("Lapp/notes/Notes$Page;", "Notes.java", file));
        assert!(!is_from("Lapp/notes/Tags;", "Tags.java", file));
        assert!(!is_from("Lapp/tags/Notes;", "Notes.java", file));
        assert!(!is_from("Lp/notes/Notes;", "Notes.java", file));
        assert!(is_from("LMain;", "Main.java", "Main.java"));
    }
}
