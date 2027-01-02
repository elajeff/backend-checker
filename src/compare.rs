use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use crate::answers;
use crate::log::{self, Moment, Statement, Transaction};
use crate::run::Run;
use crate::settings::Settings;
use crate::socket;
use crate::values::{self, Values};

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Status,
    Answer,
    Header,
    /// A list has the same items in another order.
    Order,
    /// How many more or fewer times the statement was sent.
    Statements(i32),
    /// The same statement, but with another value in it.
    Value {
        change: String,
        statement: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    pub kind: Kind,
    /// The status, field or statement that differs, without positions in lists.
    pub place: String,
    /// The text without values, and without positions in lists.
    pub what: String,
    pub text: String,
    /// The place with positions in lists, and the values without anything cut off.
    pub whole: String,
    /// Which part of a longer text it is, counted in the old one. Without it, parts were added or
    /// removed.
    pub at: Option<usize>,
    /// It's about a call to another service and not about a query.
    pub is_call: bool,
}

/// A request and what it did differently.
pub struct Changed {
    /// Which one it was. The first is 0, and the one after the last stands for the background.
    pub index: usize,
    pub request: String,
    pub changes: Vec<Difference>,
    /// None if it wasn't looked for, such as for a request that only fails because another one did.
    pub because: Option<Because>,
    /// Values the request needs that only the new version's answers didn't have.
    pub missing: Vec<String>,
    /// It could be a statement that came at another time, or a list in a random order, so it takes a
    /// second run to tell.
    pub is_unsure: bool,
}

/// The edits that changes come from, as far as undoing them showed it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Because {
    /// Such as `src/notes.js:42`.
    pub edits: Vec<String>,
    /// For some changes there was no time to find out which of the edits it is.
    pub is_wide: bool,
    /// Some changes were still there.
    pub is_partly: bool,
}

/// Two runs of one version, or the same one twice.
pub type Runs<'a> = [&'a Run; 2];

/// A request that took longer than in every run of the old version.
pub struct Slower {
    pub request: String,
    pub old: Duration,
    pub new: Duration,
}

impl Difference {
    /// `change` is ` is new` or ` is gone`, or empty if only the value is different.
    pub fn new(place: &str, change: &str, text: String) -> Self {
        let whole = place.to_string();
        let names = place
            .split('.')
            .filter(|part| part.parse::<usize>().is_err());
        let place = values::masked(&names.collect::<Vec<_>>().join("."));
        Self {
            kind: Kind::Answer,
            what: format!("{place}{change}"),
            place,
            text,
            whole,
            at: None,
            is_call: false,
        }
    }

    pub fn with_values(mut self, old: &str, new: &str) -> Self {
        self.whole += &format!(": {old} -> {new}");
        self
    }

    /// The same for the same change in another run, and for no other one.
    pub fn exact(&self) -> String {
        let text = format!("{}\n{}", self.what, self.whole);
        // FNV-1a. The one in the standard library can change with the version of Rust.
        let hash = text.bytes().fold(0xcbf29ce484222325, |hash: u64, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        format!("{hash:016x}")
    }

    fn statements(count: i32, shape: String) -> Self {
        Self {
            kind: Kind::Statements(count),
            what: format!("{} {shape}", if count > 0 { "+" } else { "-" }),
            text: format!("{count:+}x {shape}"),
            whole: format!("{count:+}x"),
            place: shape,
            at: None,
            is_call: false,
        }
    }

    /// How many more times a statement was sent.
    fn count(&self) -> i32 {
        match self.kind {
            Kind::Statements(count) => count,
            _ => 0,
        }
    }
}

/// What `new` did differently than `old`, without what also differs between the runs in `unchanged`.
///
/// A statement that comes late is counted for the request that runs by then, and that's another one
/// every time. So what can be explained that way has to be the same in the second runs, and
/// statements that aren't at a fixed request are counted over the whole run. The order of a list has
/// to be the same there too, since it's random in some queries.
pub fn changed(settings: &Settings, unchanged: Runs, old: Runs, new: Runs) -> Vec<Changed> {
    let [first, second] = unchanged;
    let background = background(unchanged, old, new);
    let fixed = values::shared_ids(first, second);
    let noise = runs(first, second, &fixed, &background);
    let found = runs(old[0], new[0], &fixed, &background);
    let again = runs(old[1], new[1], &fixed, &background);
    let old_again = runs(old[0], old[1], &fixed, &background);
    // What changes by itself, such as a password hash, the time an answer took or the order of a
    // set, does so in every request, and it can still be the same twice in one of them.
    let is_random = |change: &&Difference| {
        matches!(change.kind, Kind::Value { .. } | Kind::Header | Kind::Order)
    };
    let random: HashSet<_> = noise
        .iter()
        .chain(&old_again)
        .flatten()
        .filter(is_random)
        .map(|change| change.place.clone())
        .collect();
    let moved = &moved(&noise) | &moved(&found);
    let is_unsure = |change: &Difference| match &change.kind {
        // An answer over a WebSocket can come too late, and then the next message can prevent it.
        Kind::Statements(_) => moved.contains(&change.place) || socket::is_message(&change.place),
        Kind::Value { statement, .. } => moved.contains(statement),
        // Two items are in the same random order half of the time.
        Kind::Order => true,
        _ => false,
    };
    let made = values::Made::new(first, second, new[0]);
    let mut changed = Vec::new();
    let answers = old[0].answers.iter().zip(&new[0].answers);
    let requests = settings.sent().enumerate();
    for ((((index, request), mut changes), noise), (old, new)) in
        requests.zip(found).zip(noise).zip(answers)
    {
        let again = again.get(index).map_or(&[][..], Vec::as_slice);
        changes.retain(|change| {
            let is_noise = |other: &Difference| {
                other.place == change.place && (other.at.is_none() || other.at == change.at)
            };
            !noise.iter().any(is_noise)
                && !random.contains(&change.place)
                && (!is_unsure(change) || again.iter().any(|other| other.what == change.what))
        });
        for change in &mut changes {
            change.whole = made.without(&change.whole);
        }
        if !changes.is_empty() {
            let mut missing = new.made_up.clone();
            missing.retain(|name| !old.made_up.contains(name));
            changed.push(Changed {
                index,
                request: request.label(),
                missing,
                because: None,
                is_unsure: changes.iter().any(is_unsure),
                changes,
            });
        }
    }
    let total = settings.sent().count();
    let every_run = [unchanged, old, new].concat();
    if every_run.iter().all(|run| run.answers.len() == total) {
        let changes = unexplained(&every_run, &changed);
        if !changes.is_empty() {
            changed.push(Changed {
                index: total,
                request: "In the background".into(),
                changes,
                missing: Vec::new(),
                because: None,
                is_unsure: true,
            });
        }
    }
    changed
}

/// Whether any statement changed, and not only answers.
pub fn has_statements(changed: &[Changed]) -> bool {
    let mut changes = changed.iter().flat_map(|request| &request.changes);
    changes.any(|change| matches!(change.kind, Kind::Statements(_) | Kind::Value { .. }))
}

/// The requests that take a second run to tell.
pub fn unsure(changed: &[Changed]) -> HashSet<usize> {
    let unsure = changed.iter().filter(|request| request.is_unsure);
    unsure.map(|request| request.index).collect()
}

/// Statements that were sent less often at one request and more often at another one. An edit can do
/// that, but they can also have come late.
fn moved(found: &[Vec<Difference>]) -> HashSet<String> {
    let changes = || found.iter().flatten();
    let more = changes().filter(|change| change.count() > 0);
    let more: HashSet<_> = more.map(|change| change.place.clone()).collect();
    let less = changes().filter(|change| change.count() < 0);
    less.map(|change| change.place.clone())
        .filter(|shape| more.contains(shape))
        .collect()
}

/// How often a run sent a statement.
#[derive(Clone, Copy, Default)]
struct Sent {
    /// While answering a request.
    asked: i32,
    /// Shortly after the last one.
    late: i32,
    /// At startup or while nobody asked for anything.
    unasked: i32,
}

/// Statements that one version sent more often in the whole run, without what `changed` explains.
/// `runs` are two of the same commit, two of the old version and two of the new one.
fn unexplained(runs: &[&Run], changed: &[Changed]) -> Vec<Difference> {
    let mut sent = BTreeMap::<String, [Sent; 6]>::new();
    for (index, run) in runs.iter().enumerate() {
        for transaction in &run.transactions {
            let statements = transaction.statements.iter();
            for shape in statements.filter_map(Statement::shape) {
                let sent = &mut sent.entry(shape).or_default()[index];
                match transaction.moment {
                    Moment::Request(_) => sent.asked += 1,
                    Moment::After(_) => sent.late += 1,
                    _ => sent.unasked += 1,
                }
            }
        }
    }
    let mut found = Vec::new();
    for (shape, sent) in sent {
        let changes = changed.iter().flat_map(|request| &request.changes);
        let same = changes.filter(|change| change.place == shape);
        let listed: i32 = same.map(Difference::count).sum();
        let ever = sent.map(|sent| sent.asked + sent.late + sent.unasked > 0);
        let is_outside = sent.iter().any(|sent| sent.late + sent.unasked > 0);
        let [first, second, old, old_again, new, new_again] =
            sent.map(|sent| sent.asked + sent.late);
        // How often a job or a cache sends it depends on how long the app ran, and then only whether
        // it's sent at all counts.
        let is_fixed = !is_outside && [first, old, new] == [second, old_again, new_again];
        let is_gone = second + old > 0 && old_again > 0 && !ever[4..].contains(&true);
        let is_new = new > 0 && new_again > 0 && !ever[..4].contains(&true);
        let count = match listed {
            _ if is_fixed => new - old - listed,
            0 if is_gone || is_new => new_again - old_again,
            _ => 0,
        };
        if count != 0 {
            found.push(Difference::statements(count, shape));
        }
    }
    found
}

/// The requests that took three times as long and 100 ms longer in every run of the new version
/// than in every run of the old one. A busy computer can do less than that to unchanged code.
pub fn slower(settings: &Settings, old: &[&Run], new: &[&Run]) -> Vec<Slower> {
    let mut slower = Vec::<Slower>::new();
    for (index, request) in settings.sent().enumerate() {
        let time = |run: &&Run| run.times.get(index).copied();
        let old = old.iter().filter_map(time).max();
        let new_time = new.iter().filter_map(time).min();
        let (Some(old), Some(new_time)) = (old, new_time) else {
            break;
        };
        let request = request.label();
        let is_slower = new_time > old * 3 && new_time > old + Duration::from_millis(100);
        // One without an answer is a change already, and one that's repeated is listed once.
        if is_slower
            && new[0].answers[index].status.is_some()
            && slower.iter().all(|other| other.request != request)
        {
            slower.push(Slower {
                request,
                old,
                new: new_time,
            });
        }
    }
    slower
}

/// What each request did differently in two runs, and after them what came after the last one.
/// `fixed` are ids that have to stay the same.
fn runs(
    old: &Run,
    new: &Run,
    fixed: &HashSet<String>,
    background: &HashSet<String>,
) -> Vec<Vec<Difference>> {
    let mut values = Values::new(old, new, fixed);
    // `None` stands for the time after the last request.
    let own = |run: &'_ Run, request: Option<usize>| -> Vec<Statement> {
        let is_own = |transaction: &&Transaction| match transaction.moment {
            Moment::Request(index) => request == Some(index),
            Moment::After(_) => request.is_none(),
            _ => false,
        };
        run.transactions
            .iter()
            .filter(is_own)
            .filter(|transaction| {
                first_shape(transaction).is_none_or(|shape| !background.contains(&shape))
            })
            .flat_map(|transaction| transaction.statements.clone())
            .collect()
    };
    let answers = old.answers.iter().zip(&new.answers).enumerate();
    let mut found: Vec<_> = answers
        .map(|(index, (old_answer, new_answer))| {
            let mut found = answers::compare(old_answer, new_answer, &mut values);
            let request = Some(index);
            found.extend(statements(
                &own(old, request),
                &own(new, request),
                &mut values,
            ));
            found
        })
        .collect();
    found.push(statements(&own(old, None), &own(new, None), &mut values));
    found
}

/// First statements of the transactions that no request can be told for.
fn background(unchanged: Runs, old: Runs, new: Runs) -> HashSet<String> {
    let mut background = &unasked(unchanged) | &unasked(old);
    let sent = [unchanged, old].concat();
    let sent = sent.iter().flat_map(|run| &run.transactions);
    let sent: HashSet<_> = sent.filter_map(first_shape).collect();
    // One that a request sent before and doesn't anymore has changed.
    background.extend(&unasked(new) - &sent);
    background
}

/// First statements of the transactions that a version sends at startup, while nobody asks for
/// anything, or at another request each time.
fn unasked(runs: Runs) -> HashSet<String> {
    let mut sent = HashMap::<String, [HashSet<Moment>; 2]>::new();
    for (index, run) in runs.iter().enumerate() {
        for transaction in &run.transactions {
            if let Some(shape) = first_shape(transaction) {
                sent.entry(shape).or_default()[index].insert(transaction.moment);
            }
        }
    }
    let requests = |moments: HashSet<Moment>| {
        let is_request = |moment: &&Moment| matches!(moment, Moment::Request(_));
        moments.iter().filter(is_request).count()
    };
    sent.retain(|_, [one, other]| {
        let all = &*one | &*other;
        // The app was asked whether it's ready during startup, and a request can run the same query.
        all.contains(&Moment::Startup) && !all.contains(&Moment::ReadyCheck)
            || all
                .iter()
                .any(|moment| matches!(moment, Moment::Idle | Moment::After(_)))
            || requests(&*one & &*other) * 2 < requests(all)
    });
    sent.into_keys().collect()
}

fn first_shape(transaction: &Transaction) -> Option<String> {
    let mut shapes = transaction.statements.iter().filter_map(Statement::shape);
    shapes.find(|shape| !shape.starts_with("BEGIN") && !shape.starts_with("START TRANSACTION"))
}

/// Statements that were sent more or less often, or with other values.
fn statements(old: &[Statement], new: &[Statement], values: &mut Values) -> Vec<Difference> {
    let mut sent = BTreeMap::<String, [Vec<Vec<Vec<String>>>; 2]>::new();
    let mut calls = HashSet::new();
    for (version, statements) in [old, new].into_iter().enumerate() {
        for statement in statements {
            if let Some(shape) = statement.shape() {
                if statement.kind != log::Kind::Query {
                    calls.insert(shape.clone());
                }
                sent.entry(shape).or_default()[version].push(statement.values());
            }
        }
    }
    let mut found = Vec::new();
    for (shape, [old, new]) in sent {
        let count = new.len() as i32 - old.len() as i32;
        let is_call = calls.contains(&shape);
        if count != 0 {
            found.push(Difference {
                is_call,
                ..Difference::statements(count, shape)
            });
        } else {
            found.extend(other_values(&shape, is_call, old, new, values));
        }
    }
    found
}

fn other_values(
    shape: &str,
    is_call: bool,
    old: Vec<Vec<Vec<String>>>,
    mut new: Vec<Vec<Vec<String>>>,
    values: &mut Values,
) -> Vec<Difference> {
    // Some apps send statements at the same time, so they can come in another order.
    let mut left = Vec::new();
    for sent in old {
        let same = |other: &Vec<Vec<String>>| {
            sent.len() == other.len() && sent.iter().zip(other).all(|(a, b)| values.same_list(a, b))
        };
        match new.iter().position(same) {
            Some(position) => drop(new.remove(position)),
            None => left.push(sent),
        }
    }
    let mut found = Vec::new();
    let mut add = |name: &str, what: &str, change: String, whole: String| {
        let difference = Difference {
            text: format!("{change} in {shape}"),
            place: format!("{name} in {shape}"),
            what: format!("{what} in {shape}"),
            kind: Kind::Value {
                change,
                statement: shape.into(),
            },
            whole,
            at: None,
            is_call,
        };
        if !found.contains(&difference) {
            found.push(difference);
        }
    };
    for (old, new) in left.iter().zip(&new) {
        if is_call {
            for field in answers::bodies(&old[0][0], &new[0][0], values) {
                // With the position in a list or text, so one random part doesn't hide the others.
                let name = field.text.split([':', ' ']).next().unwrap_or_default();
                let name = match field.at {
                    Some(at) => format!("{name} {at}"),
                    None => name.into(),
                };
                add(&name, &field.what, field.text.clone(), field.whole);
            }
            continue;
        }
        for index in 0..old.len().max(new.len()) {
            let value =
                |sent: &[Vec<String>]| sent.get(index).cloned().unwrap_or(vec!["nothing".into()]);
            let (old, new) = (value(old), value(new));
            if values.same_list(&old, &new) {
                continue;
            }
            let (old, new) = (old.join(", "), new.join(", "));
            let name = format!("value {}", index + 1);
            let change = format!("{name}: {}", change(&old, &new)).replace('\n', "\\n");
            add(&name, &name, change, format!("{old} -> {new}"));
        }
    }
    found
}

pub fn change(old: &str, new: &str) -> String {
    if cut(old) != cut(new) {
        return format!("{} -> {}", cut(old), cut(new));
    }
    // They only differ further on, such as an error message that quotes a line of code.
    let pairs = old.chars().zip(new.chars());
    let same = pairs.take_while(|(old, new)| old == new).count();
    let part = |text: &str| cut(&text.chars().skip(same - 20).collect::<String>());
    format!("...{} -> ...{}", part(old), part(new))
}

pub fn cut(text: &str) -> String {
    cut_at(text, 80)
}

pub fn cut_at(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::requests::Answer;

    fn texts(found: Vec<Difference>) -> Vec<String> {
        found
            .into_iter()
            .map(|difference| difference.text)
            .collect()
    }

    const FIRST: Moment = Moment::Request(0);
    const SECOND: Moment = Moment::Request(1);

    fn run(transactions: &[(Moment, &[&str])]) -> Run {
        let transaction = |(moment, statements): &(Moment, &[&str])| Transaction {
            moment: *moment,
            statements: statements.iter().map(|sql| statement(sql, &[])).collect(),
        };
        Run {
            answers: vec![Answer::default(), Answer::default()],
            transactions: transactions.iter().map(transaction).collect(),
            ..Run::default()
        }
    }

    fn statement(sql: &str, parameters: &[&str]) -> Statement {
        Statement {
            sql: sql.into(),
            parameters: parameters.iter().map(|value| value.to_string()).collect(),
            ..Statement::default()
        }
    }

    #[test]
    fn compares_the_values_of_the_same_statement() {
        let sql = "UPDATE notes SET pinned = $1 WHERE id = $2";
        let compared = |old: &[Statement], new: &[Statement]| {
            let run = run(&[]);
            let fixed = HashSet::new();
            texts(statements(old, new, &mut Values::new(&run, &run, &fixed)))
        };
        let (first, second) = (statement(sql, &["t", "1"]), statement(sql, &["t", "2"]));
        assert_eq!(
            compared(
                &[first.clone(), second.clone()],
                &[second.clone(), first.clone()]
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            compared(
                &[first.clone(), second],
                &[statement(sql, &["f", "2"]), first]
            ),
            ["value 1: t -> f in UPDATE notes SET pinned = ? WHERE id = ?"]
        );
        let sql = "SELECT * FROM notes WHERE id IN ($1, $2) LIMIT 5";
        let list = |ids: &[&str]| [statement(sql, ids)];
        assert_eq!(
            compared(&list(&["1", "2"]), &list(&["2", "1"])),
            Vec::<String>::new()
        );
        assert_eq!(
            compared(&list(&["1", "2"]), &list(&["3", "1"])),
            ["value 1: 1, 2 -> 3, 1 in SELECT * FROM notes WHERE id IN (?) LIMIT ?"]
        );
    }

    fn first_request(old: &Run, new: &Run, background: &HashSet<String>) -> Vec<String> {
        texts(runs(old, new, &HashSet::new(), background).remove(0))
    }

    #[test]
    fn counts_statements_of_the_same_request() {
        let old = run(&[
            (FIRST, &["BEGIN", "SELECT a + 1", "COMMIT"]),
            (SECOND, &["SELECT a + 1"]),
        ]);
        let new = run(&[(FIRST, &["SELECT a + 2"]), (FIRST, &["SELECT a + 3"])]);
        assert_eq!(
            first_request(&old, &new, &HashSet::new()),
            ["-1x BEGIN", "-1x COMMIT", "+1x SELECT a + ?"]
        );
    }

    #[test]
    fn leaves_out_background_work_but_not_the_ready_check() {
        let job: &[&str] = &["BEGIN", "SELECT * FROM jobs", "DELETE FROM jobs", "COMMIT"];
        let old = run(&[
            (Moment::Idle, job),
            (Moment::ReadyCheck, job),
            (Moment::Startup, &["SELECT * FROM vets"]),
            (Moment::ReadyCheck, &["SELECT * FROM vets"]),
        ]);
        let new = run(&[(FIRST, job), (FIRST, &["SELECT * FROM vets"])]);
        let background = background([&old; 2], [&old; 2], [&new; 2]);
        assert_eq!(
            first_request(&old, &new, &background),
            ["+1x SELECT * FROM vets"]
        );
    }

    #[test]
    fn leaves_out_a_job_that_was_at_another_request_each_time() {
        let job: &[&str] = &["BEGIN", "DELETE FROM sessions", "COMMIT"];
        let asked: &[&str] = &["SELECT * FROM users"];
        let old = run(&[(FIRST, asked), (FIRST, job)]);
        let again = run(&[(FIRST, asked), (SECOND, asked), (SECOND, job)]);
        let background = unasked([&old, &again]);
        assert_eq!(background, HashSet::from(["DELETE FROM sessions".into()]));
    }

    #[test]
    fn a_random_token_does_not_hide_the_rest_of_the_page() {
        let page = |title: &str, token: &str, notes: &str| {
            let body = format!(
                "<h1>{title}</h1>\n<form>\n<input name=\"token\" value=\"{token}\">\n</form>\n{notes}"
            );
            let answer = Answer {
                status: Some(200),
                body,
                ..Answer::default()
            };
            Run {
                answers: vec![answer, Answer::default()],
                ..Run::default()
            }
        };
        let note = "<p>First</p>";
        let old = [&page("Notes", "Xq3", note), &page("Notes", "b9K", note)];
        let same = [&page("Notes", "Zt7", note), &page("Notes", "mW2", note)];
        assert_eq!(changes(old, same), []);
        let more = "<p>New</p><p>First</p>";
        let new = [&page("Noets", "Zt7", more), &page("Noets", "mW2", more)];
        let expected = [
            r#"answer: "<h1>Notes" -> "<h1>Noets""#,
            r#"answer: "" -> "<p>New</p>""#,
        ];
        let expected = expected.map(String::from).to_vec();
        assert_eq!(changes(old, new), [(0, expected)]);
    }

    /// The changes of every request, after its position.
    fn changes(old: Runs, new: Runs) -> Vec<(usize, Vec<String>)> {
        let settings = "request = [{ send = 'GET /a' }, { send = 'GET /b' }]\n[app]\nstart = ''";
        let settings: Settings = toml::from_str(settings).unwrap();
        let changed = changed(&settings, old, old, new);
        let changed = changed.into_iter();
        changed
            .map(|request| (request.index, texts(request.changes)))
            .collect()
    }

    #[test]
    fn a_statement_that_came_late_is_no_change() {
        let sent = |moment| run(&[(moment, &["INSERT INTO visits VALUES (1)"])]);
        let (first, second) = (sent(FIRST), sent(SECOND));
        let moved = [
            (0, vec!["-1x INSERT INTO visits VALUES (?)".into()]),
            (1, vec!["+1x INSERT INTO visits VALUES (?)".into()]),
        ];
        // It didn't come late if it's there every time.
        assert_eq!(changes([&first; 2], [&second; 2]), moved);
        assert_eq!(changes([&first; 2], [&second, &first]), []);
    }

    #[test]
    fn a_list_in_a_random_order_is_no_change() {
        let answered = |body: &str| {
            let mut run = run(&[]);
            run.answers[0].status = Some(200);
            run.answers[0].body = body.into();
            run
        };
        let (first, second) = (answered(r#"["a", "b"]"#), answered(r#"["b", "a"]"#));
        let is_found = |old, new| !changes(old, new).is_empty();
        assert!(is_found([&first; 2], [&second; 2]));
        assert!(!is_found([&first; 2], [&second, &first]));
        assert!(!is_found([&first, &second], [&second, &first]));
        assert!(!is_found([&first, &second], [&second; 2]));
    }

    #[test]
    fn lists_what_no_request_sends_anymore() {
        let late = Moment::After(Instant::now());
        let job: &[&str] = &["DELETE FROM sessions"];
        let email: &[&str] = &["INSERT INTO emails VALUES (1)"];
        let old = run(&[(FIRST, email), (late, job), (late, job)]);
        let again = run(&[(SECOND, email), (late, job)]);
        let new = run(&[(late, job)]);
        assert_eq!(changes([&old, &again], [&again; 2]), []);
        assert_eq!(
            changes([&old, &again], [&new; 2]),
            [(2, vec!["-1x INSERT INTO emails VALUES (?)".into()])]
        );
    }
}
