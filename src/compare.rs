use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use crate::answers;
use crate::proxy::{Moment, Statement, Transaction};
use crate::run::Run;
use crate::settings::Settings;
use crate::sql;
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
}

/// A request and what it did differently.
pub struct Changed {
    /// Which one it was. The first is 0.
    pub index: usize,
    pub request: String,
    pub changes: Vec<Difference>,
    /// Values the request needs that only the new version's answers didn't have.
    pub missing: Vec<String>,
}

/// A request that took longer than in every run of the old version.
pub struct Slower {
    pub request: String,
    pub old: Duration,
    pub new: Duration,
}

impl Difference {
    /// `change` is ` is new` or ` is gone`, or empty if only the value is different.
    pub fn new(place: &str, change: &str, text: String) -> Self {
        let names = place
            .split('.')
            .filter(|part| part.parse::<usize>().is_err());
        let place = values::masked(&names.collect::<Vec<_>>().join("."));
        Self {
            kind: Kind::Answer,
            what: format!("{place}{change}"),
            place,
            text,
        }
    }
}

/// What `new` did differently, without what also differs between the two runs in `unchanged`.
pub fn changed(settings: &Settings, old: &Run, new: &Run, unchanged: [&Run; 2]) -> Vec<Changed> {
    let [first, second] = unchanged;
    let background = background(unchanged, &[first, second, old, new]);
    let fixed = values::shared_ids(first, second);
    let noise = runs(first, second, &fixed, &background);
    let found = runs(old, new, &fixed, &background);
    // What changes by itself, such as a password hash, the time an answer took or the order of a
    // set, does so in every request, and it can still be the same twice in one of them.
    let is_random = |change: &&Difference| {
        matches!(change.kind, Kind::Value { .. } | Kind::Header | Kind::Order)
    };
    let random: HashSet<_> = noise
        .iter()
        .flatten()
        .filter(is_random)
        .map(|change| change.place.clone())
        .collect();
    let mut changed = Vec::new();
    let answers = old.answers.iter().zip(&new.answers);
    let requests = settings.sent().enumerate();
    for ((((index, request), mut changes), noise), (old, new)) in
        requests.zip(found).zip(noise).zip(answers)
    {
        changes.retain(|change| {
            noise.iter().all(|other| other.place != change.place) && !random.contains(&change.place)
        });
        if !changes.is_empty() {
            let mut missing = new.made_up.clone();
            missing.retain(|name| !old.made_up.contains(name));
            changed.push(Changed {
                index,
                request: request.label(),
                changes,
                missing,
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

/// How many requests later a statement can be counted if it came late.
const MOST_LATE: usize = 5;

/// The requests that sent a statement less often while one of the next sent it more often, or the
/// other way round. An edit can do that, but the app can also have sent it so long after the answer
/// that the next request was there already.
pub fn moved(changed: &[Changed]) -> HashSet<usize> {
    let counts: Vec<_> = changed
        .iter()
        .flat_map(|request| request.changes.iter().map(|change| (request.index, change)))
        .filter_map(|(index, change)| match change.kind {
            Kind::Statements(count) => Some((index, &change.place, count.signum())),
            _ => None,
        })
        .collect();
    let mut moved = HashSet::new();
    for (index, place, sign) in &counts {
        let next = index + 1..=index + MOST_LATE;
        let came_later = counts.iter().any(|(other, same_place, opposite)| {
            next.contains(other) && same_place == place && *opposite == -sign
        });
        if came_later {
            moved.insert(*index);
        }
    }
    moved
}

/// Puts the statements back that came so late in `run` that they were counted for a later request.
/// `again` is another run of the same version that waited longer after the requests in `waited`, so
/// it shows which statements are theirs.
pub fn align(run: &mut Run, again: &Run, waited: &HashSet<usize>) {
    let sent = |transaction: &Transaction| -> Option<(usize, Vec<_>)> {
        let Moment::Request(index) = transaction.moment else {
            return None;
        };
        let statements = transaction.statements.iter();
        Some((index, statements.map(|one| sql::shape(&one.sql)).collect()))
    };
    let mut expected: Vec<_> = again.transactions.iter().filter_map(sent).collect();
    let mut left = Vec::new();
    // Backwards, since a late one comes before what its new request sent itself.
    for transaction in run.transactions.iter_mut().rev() {
        let Some(sent) = sent(transaction) else {
            continue;
        };
        match expected.iter().position(|other| *other == sent) {
            Some(position) => drop(expected.remove(position)),
            None => left.push((sent, transaction)),
        }
    }
    expected.retain(|(index, _)| waited.contains(index));
    for (index, shapes) in expected {
        let next = index + 1..=index + MOST_LATE;
        let first = left
            .iter()
            .rposition(|((later, same), _)| next.contains(later) && *same == shapes);
        if let Some(first) = first {
            left.remove(first).1.moment = Moment::Request(index);
        }
    }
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

/// What each request did differently in two runs. `fixed` are ids that have to stay the same.
fn runs(
    old: &Run,
    new: &Run,
    fixed: &HashSet<String>,
    background: &HashSet<String>,
) -> Vec<Vec<Difference>> {
    let mut values = Values::new(old, new, fixed);
    let own = |run: &'_ Run, index: usize| -> Vec<Statement> {
        run.transactions
            .iter()
            .filter(|transaction| transaction.moment == Moment::Request(index))
            .filter(|transaction| {
                first_shape(transaction).is_none_or(|shape| !background.contains(&shape))
            })
            .flat_map(|transaction| transaction.statements.clone())
            .collect()
    };
    let answers = old.answers.iter().zip(&new.answers).enumerate();
    answers
        .map(|(index, (old_answer, new_answer))| {
            let mut found = answers::compare(old_answer, new_answer, &mut values);
            found.extend(statements(&own(old, index), &own(new, index), &mut values));
            found
        })
        .collect()
}

/// First statements of the transactions that run while nothing is asked, at startup, or at another
/// request each time. `unchanged` are two runs of the same version.
fn background(unchanged: [&Run; 2], runs: &[&Run]) -> HashSet<String> {
    let first_during = |moment| -> HashSet<String> {
        runs.iter()
            .flat_map(|run| &run.transactions)
            .filter(|transaction| transaction.moment == moment)
            .filter_map(first_shape)
            .collect()
    };
    // The app was asked whether it's ready during startup, and a request can run the same query.
    let startup = &first_during(Moment::Startup) - &first_during(Moment::ReadyCheck);
    let mut background = &startup | &first_during(Moment::Idle);

    // A job that runs every full minute does so in both, but they aren't at the same request then.
    let during_requests = unchanged.map(|run| -> HashSet<(Moment, String)> {
        let transactions = run.transactions.iter();
        transactions
            .filter(|transaction| matches!(transaction.moment, Moment::Request(_)))
            .filter_map(|transaction| {
                let shape = first_shape(transaction)?;
                Some((transaction.moment, shape))
            })
            .collect()
    });
    let [one, other] = &during_requests;
    let asked: HashSet<_> = (one & other).into_iter().map(|(_, shape)| shape).collect();
    let all = (one | other).into_iter().map(|(_, shape)| shape);
    background.extend(all.filter(|shape| !asked.contains(shape)));
    background
}

fn first_shape(transaction: &Transaction) -> Option<String> {
    let mut shapes = transaction
        .statements
        .iter()
        .filter_map(|statement| sql::shape(&statement.sql));
    shapes.find(|shape| !shape.starts_with("BEGIN") && !shape.starts_with("START TRANSACTION"))
}

/// Statements that were sent more or less often, or with other values.
fn statements(old: &[Statement], new: &[Statement], values: &mut Values) -> Vec<Difference> {
    let mut sent = BTreeMap::<String, [Vec<Vec<String>>; 2]>::new();
    for (version, statements) in [old, new].into_iter().enumerate() {
        for statement in statements {
            if let Some(shape) = sql::shape(&statement.sql) {
                let values = sql::values(&statement.sql, &statement.parameters);
                sent.entry(shape).or_default()[version].push(values);
            }
        }
    }
    let mut found = Vec::new();
    for (shape, [old, new]) in sent {
        let count = new.len() as i32 - old.len() as i32;
        if count != 0 {
            found.push(Difference {
                kind: Kind::Statements(count),
                what: format!("{} {shape}", if count > 0 { "+" } else { "-" }),
                text: format!("{count:+}x {shape}"),
                place: shape,
            });
        } else {
            found.extend(other_values(&shape, old, new, values));
        }
    }
    found
}

fn other_values(
    shape: &str,
    old: Vec<Vec<String>>,
    mut new: Vec<Vec<String>>,
    values: &mut Values,
) -> Vec<Difference> {
    // Some apps send statements at the same time, so they can come in another order.
    let mut left = Vec::new();
    for sent in old {
        let same = |other: &Vec<String>| {
            sent.len() == other.len() && sent.iter().zip(other).all(|(a, b)| values.same(a, b))
        };
        match new.iter().position(same) {
            Some(position) => drop(new.remove(position)),
            None => left.push(sent),
        }
    }
    let mut found = Vec::new();
    for (old, new) in left.iter().zip(&new) {
        for index in 0..old.len().max(new.len()) {
            let value = |sent: &[String]| sent.get(index).cloned().unwrap_or("nothing".into());
            let (old, new) = (value(old), value(new));
            if values.same(&old, &new) {
                continue;
            }
            let name = format!("value {}", index + 1);
            let change = format!("{name}: {}", change(&old, &new)).replace('\n', "\\n");
            let difference = Difference {
                text: format!("{change} in {shape}"),
                place: format!("{name} in {shape}"),
                what: format!("{name} in {shape}"),
                kind: Kind::Value {
                    change,
                    statement: shape.into(),
                },
            };
            if !found.contains(&difference) {
                found.push(difference);
            }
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
        assert_eq!(
            first_request(&old, &new, &background([&old, &old], &[&old, &new])),
            ["+1x SELECT * FROM vets"]
        );
    }

    #[test]
    fn leaves_out_a_job_that_was_at_another_request_each_time() {
        let job: &[&str] = &["BEGIN", "DELETE FROM sessions", "COMMIT"];
        let asked: &[&str] = &["SELECT * FROM users"];
        let old = run(&[(FIRST, asked), (FIRST, job)]);
        let again = run(&[(FIRST, asked), (SECOND, asked), (SECOND, job)]);
        let background = background([&old, &again], &[]);
        assert_eq!(background, HashSet::from(["DELETE FROM sessions".into()]));
    }

    #[test]
    fn puts_late_statements_back() {
        let settings = "request = [{ send = 'GET /a' }, { send = 'GET /b' }]\n[app]\nstart = ''";
        let settings: Settings = toml::from_str(settings).unwrap();
        let late = "INSERT INTO visits VALUES (1)";
        let on_time = "INSERT INTO visits VALUES (2)";
        let sent = |moment| run(&[(moment, &[late]), (SECOND, &[on_time])]);
        let (old, mut new) = (sent(FIRST), sent(SECOND));
        let moved = moved(&changed(&settings, &old, &new, [&old, &old]));
        assert_eq!(moved, HashSet::from([0]));

        // It didn't come late if it's there every time.
        align(&mut new, &sent(SECOND), &moved);
        assert_eq!(new.transactions, sent(SECOND).transactions);
        align(&mut new, &old, &moved);
        assert_eq!(new.transactions, old.transactions);
    }
}
