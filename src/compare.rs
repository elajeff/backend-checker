use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

use serde_json::Value;

use crate::proxy::{Moment, Statement, Transaction};
use crate::requests::Answer;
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
    pub request: String,
    pub changes: Vec<Difference>,
    /// Values the request needs that only the new version's answers didn't have.
    pub missing: Vec<String>,
}

/// A request that took longer than in both runs of the old version.
pub struct Slower {
    pub request: String,
    pub old: Duration,
    pub new: Duration,
}

impl Difference {
    /// `change` is ` is new` or ` is gone`, or empty if only the value is different.
    fn new(place: &str, change: &str, text: String) -> Self {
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
    for (((request, mut changes), noise), (old, new)) in
        settings.sent().zip(found).zip(noise).zip(answers)
    {
        changes.retain(|change| {
            noise.iter().all(|other| other.place != change.place) && !random.contains(&change.place)
        });
        if !changes.is_empty() {
            let mut missing = new.made_up.clone();
            missing.retain(|name| !old.made_up.contains(name));
            changed.push(Changed {
                request: request.label(),
                changes,
                missing,
            });
        }
    }
    changed
}

/// The requests that took three times as long and 100 ms longer in every run of the new version
/// than in both runs of the old one. A busy computer can do less than that to unchanged code.
pub fn slower(settings: &Settings, old: [&Run; 2], new: &[&Run]) -> Vec<Slower> {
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
                first(&shapes(transaction)).is_none_or(|shape| !background.contains(shape))
            })
            .flat_map(|transaction| transaction.statements.clone())
            .collect()
    };
    let answers = old.answers.iter().zip(&new.answers).enumerate();
    answers
        .map(|(index, (old_answer, new_answer))| {
            let mut found = compare_answers(old_answer, new_answer, &mut values);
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
            .filter_map(|transaction| first(&shapes(transaction)).cloned())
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
                let shape = first(&shapes(transaction)).cloned()?;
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

fn shapes(transaction: &Transaction) -> Vec<String> {
    let statements = transaction.statements.iter();
    statements
        .filter_map(|statement| sql::shape(&statement.sql))
        .collect()
}

fn first(shapes: &[String]) -> Option<&String> {
    shapes
        .iter()
        .find(|shape| !shape.starts_with("BEGIN") && !shape.starts_with("START TRANSACTION"))
}

fn compare_answers(old: &Answer, new: &Answer, values: &mut Values) -> Vec<Difference> {
    let mut found = Vec::new();
    if old.status != new.status {
        let text = format!("status {} -> {}", old.status(), new.status());
        found.push(Difference {
            kind: Kind::Status,
            what: text.clone(),
            ..Difference::new("status", "", text)
        });
    }
    if old.status.is_none() || new.status.is_none() {
        return found;
    }
    compare_headers(&old.headers, &new.headers, values, &mut found);
    // In a fixed order, since equal changes are only grouped if they're listed the same way.
    let parsed = |body: &str| {
        serde_json::from_str(body).map(|mut body: Value| {
            body.sort_all_objects();
            body
        })
    };
    match (parsed(&old.body), parsed(&new.body)) {
        (Ok(old), Ok(new)) => compare_json("", &old, &new, values, &mut found),
        _ => compare_json(
            "",
            &Value::String(old.body.clone()),
            &Value::String(new.body.clone()),
            values,
            &mut found,
        ),
    }
    found
}

type Headers = BTreeMap<String, String>;

fn compare_headers(
    old: &[(String, String)],
    new: &[(String, String)],
    values: &mut Values,
    found: &mut Vec<Difference>,
) {
    let (old, new) = (by_place(old), by_place(new));
    let places: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    for place in places {
        let (change, value) = match (old.get(place), new.get(place)) {
            (Some(old), Some(new)) if values.same(old, new) => continue,
            (Some(old), Some(new)) => ("", format!(": {}", change(old, new))),
            (Some(old), None) if old.is_empty() => (" is gone", String::new()),
            (Some(old), None) => (" is gone", format!(", was {}", cut(old))),
            (None, Some(new)) if !new.is_empty() => (" is new", format!(": {}", cut(new))),
            (None, _) => (" is new", String::new()),
        };
        found.push(Difference {
            kind: Kind::Header,
            ..Difference::new(place, change, format!("{place}{change}{value}"))
        });
    }
}

/// A cookie's value and each of its options get their own place, since only the value is
/// different in every run.
fn by_place(headers: &[(String, String)]) -> Headers {
    let mut places = Headers::new();
    for (name, value) in headers {
        if name != "set-cookie" {
            let values = places.entry(format!("header {name}")).or_default();
            *values += if values.is_empty() { "" } else { ", " };
            *values += value;
            continue;
        }
        let mut parts = value
            .split(';')
            .map(|part| part.trim().split_once('=').unwrap_or((part.trim(), "")));
        let (cookie, content) = parts.next().unwrap_or_default();
        places.insert(format!("cookie {cookie}"), content.into());
        for (option, setting) in parts {
            let option = option.to_lowercase();
            places.insert(format!("cookie {cookie} {option}"), setting.into());
        }
    }
    places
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

fn compare_json(
    path: &str,
    old: &Value,
    new: &Value,
    values: &mut Values,
    found: &mut Vec<Difference>,
) {
    let inside = |key: &str| match path {
        "" => key.to_string(),
        _ => format!("{path}.{key}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in old {
                match new.get(key) {
                    Some(other) => compare_json(&inside(key), value, other, values, found),
                    None => found.push(Difference::new(
                        &inside(key),
                        " is gone",
                        format!("{} is gone, was {}", inside(key), short(value)),
                    )),
                }
            }
            for (key, value) in new.iter().filter(|(key, _)| !old.contains_key(*key)) {
                let text = format!("{} is new: {}", inside(key), short(value));
                found.push(Difference::new(&inside(key), " is new", text));
            }
        }
        (Value::Array(old), Value::Array(new)) => compare_lists(path, old, new, values, found),
        _ if !values.same(&old.to_string(), &new.to_string()) => {
            let text = format!("{name}: {}", change(&old.to_string(), &new.to_string()));
            found.push(Difference::new(name, "", text));
        }
        _ => {}
    }
}

/// Comparing two lists goes through many pairs of items, so their texts are only made once.
struct Item<'a> {
    index: usize,
    value: &'a Value,
    text: Text,
    id: Option<Text>,
}

struct Text {
    whole: String,
    /// The same for two texts that only differ in what changes by itself.
    masked: String,
}

impl Text {
    fn new(value: &Value) -> Self {
        let whole = value.to_string();
        let masked = values::masked(&whole);
        Self { whole, masked }
    }

    fn same(&self, other: &Self, values: &mut Values) -> bool {
        self.masked == other.masked && values.same(&self.whole, &other.whole)
    }
}

fn items(list: &[Value]) -> Vec<Item<'_>> {
    let items = list.iter().enumerate();
    items
        .map(|(index, value)| Item {
            index,
            value,
            text: Text::new(value),
            id: value.get("id").map(Text::new),
        })
        .collect()
}

fn compare_lists(
    path: &str,
    old: &[Value],
    new: &[Value],
    values: &mut Values,
    found: &mut Vec<Difference>,
) {
    let inside = |index: usize| match path {
        "" => index.to_string(),
        _ => format!("{path}.{index}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    let same_length = old.len() == new.len();
    let mut moved = false;
    let (mut gone, mut added) = match same_length {
        true => not_in_both(items(old), items(new), values, &mut moved),
        // The items don't line up, so comparing them one by one would report every item after the
        // first missing one.
        false => unmatched(items(old), items(new), values),
    };
    // An item that's in both but has changed is compared field by field.
    gone.retain(|old| {
        let same_id = |new: &Item| match (&old.id, &new.id) {
            (Some(old), Some(new)) => old.same(new, values),
            _ => false,
        };
        let Some(position) = added.iter().position(same_id) else {
            return true;
        };
        let new = added.remove(position);
        moved |= same_length && new.index != old.index;
        compare_json(&inside(old.index), old.value, new.value, values, found);
        false
    });
    if same_length && !moved {
        for (old, new) in gone.iter().zip(added) {
            compare_json(&inside(old.index), old.value, new.value, values, found);
        }
        return;
    }
    if moved && gone.is_empty() {
        found.push(Difference {
            kind: Kind::Order,
            ..Difference::new(
                &format!("order of {name}"),
                "",
                format!("{name}: the items are in another order"),
            )
        });
        return;
    }
    let mut text = format!("{name}: {} -> {} items", old.len(), new.len());
    for (what, items) in [("gone", gone), ("new", added)] {
        if !items.is_empty() {
            text += &format!(", {what}: {}", first_items(&items));
        }
    }
    found.push(Difference::new(name, "", text));
}

/// The items of both lists that aren't anywhere in the other one.
fn not_in_both<'a>(
    old: Vec<Item<'a>>,
    new: Vec<Item<'a>>,
    values: &mut Values,
    moved: &mut bool,
) -> (Vec<Item<'a>>, Vec<Item<'a>>) {
    let pairs = old.into_iter().zip(new);
    let (mut gone, mut added): (Vec<_>, Vec<_>) = pairs
        .filter(|(old, new)| !old.text.same(&new.text, values))
        .unzip();
    gone.retain(|item| {
        let same = |other: &Item| item.text.same(&other.text, values);
        let position = added.iter().position(same);
        if let Some(position) = position {
            added.remove(position);
            *moved = true;
        }
        position.is_none()
    });
    (gone, added)
}

/// The items of both lists that aren't in the other one, going through them in order.
fn unmatched<'a>(
    old: Vec<Item<'a>>,
    mut added: Vec<Item<'a>>,
    values: &mut Values,
) -> (Vec<Item<'a>>, Vec<Item<'a>>) {
    let mut gone = Vec::new();
    let mut next = 0;
    for item in old {
        let same = |other: &Item| item.text.same(&other.text, values);
        match added[next..].iter().position(same) {
            Some(skipped) => {
                next += skipped;
                added.remove(next);
            }
            None => gone.push(item),
        }
    }
    (gone, added)
}

fn first_items(items: &[Item]) -> String {
    const SHOWN: usize = 2;
    let shown: Vec<_> = items
        .iter()
        .take(SHOWN)
        .map(|item| short(&without_nested(item.value)))
        .collect();
    match items.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// The id and the plain fields of an item, since only the start of it is shown.
fn without_nested(item: &Value) -> Value {
    let Value::Object(fields) = item else {
        return item.clone();
    };
    let id = fields.get_key_value("id").into_iter();
    let others = fields
        .iter()
        .filter(|(name, value)| *name != "id" && !value.is_object() && !value.is_array());
    let kept = id.chain(others);
    Value::Object(
        kept.map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    )
}

fn change(old: &str, new: &str) -> String {
    if cut(old) != cut(new) {
        return format!("{} -> {}", cut(old), cut(new));
    }
    // They only differ further on, such as an error message that quotes a line of code.
    let pairs = old.chars().zip(new.chars());
    let same = pairs.take_while(|(old, new)| old == new).count();
    let part = |text: &str| cut(&text.chars().skip(same - 20).collect::<String>());
    format!("...{} -> ...{}", part(old), part(new))
}

fn short(value: &Value) -> String {
    cut(&value.to_string())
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

    fn texts(found: Vec<Difference>) -> Vec<String> {
        found
            .into_iter()
            .map(|difference| difference.text)
            .collect()
    }

    fn differences(old: &str, new: &str) -> Vec<String> {
        let answer = |body: &str| Answer {
            status: Some(200),
            headers: Vec::new(),
            body: body.into(),
            not_saved: Vec::new(),
            made_up: Vec::new(),
        };
        let run = run(&[]);
        let fixed = HashSet::new();
        let mut values = Values::new(&run, &run, &fixed);
        texts(compare_answers(&answer(old), &answer(new), &mut values))
    }

    #[test]
    fn names_the_fields_that_changed() {
        assert_eq!(
            differences(
                r#"{"user":{"name":"Ria","bio":null},"tags":["a","b"],"count":2}"#,
                r#"{"user":{"name":"Ria","password":"$2a"},"tags":["a","c"],"count":6}"#,
            ),
            [
                "count: 2 -> 6",
                r#"tags.1: "b" -> "c""#,
                "user.bio is gone, was null",
                r#"user.password is new: "$2a""#,
            ]
        );
        assert_eq!(
            differences("[1,2,3]", "[2,3]"),
            ["answer: 3 -> 2 items, gone: 1"]
        );
        assert_eq!(
            differences("[1,2]", "[2,3,4,5]"),
            ["answer: 2 -> 4 items, gone: 1, new: 3, 4 and 1 more"]
        );
        // The first item changed too.
        assert_eq!(
            differences(
                r#"[{"id":1,"a":1},{"a":1,"by":{"id":3},"id":2}]"#,
                r#"[{"id":1,"a":2}]"#
            ),
            [
                "0.a: 1 -> 2",
                r#"answer: 2 -> 1 items, gone: {"id":2,"a":1}"#
            ]
        );
        assert_eq!(
            differences("[1,2,3]", "[2,3,4]"),
            ["answer: 3 -> 3 items, gone: 1, new: 4"]
        );
        assert_eq!(
            differences("<p>old</p>", "<p>new</p>"),
            [r#"answer: "<p>old</p>" -> "<p>new</p>""#]
        );
        let long = "a line of code, ".repeat(10);
        assert_eq!(
            differences(&format!("{long}cost 10"), &format!("{long}cost 13")),
            [r#"answer: ...line of code, cost 10" -> ...line of code, cost 13""#]
        );
    }

    #[test]
    fn tells_a_new_order_from_changed_items() {
        let pets = r#"{"pets":[{"id":1,"visits":["a","b"]},{"id":2,"visits":[]}]}"#;
        assert_eq!(
            differences(
                pets,
                r#"{"pets":[{"id":2,"visits":[]},{"id":1,"visits":["b","a"]}]}"#
            ),
            [
                "pets.0.visits: the items are in another order",
                "pets: the items are in another order"
            ]
        );
        assert_eq!(
            differences(
                pets,
                r#"{"pets":[{"id":2,"visits":["c"]},{"id":1,"visits":["a","b"]}]}"#
            ),
            [
                "pets.1.visits: 0 -> 1 items, new: \"c\"",
                "pets: the items are in another order"
            ]
        );
    }

    #[test]
    fn compares_headers_and_cookie_options() {
        let headers = |cookie: &str, location: &str| {
            [("location", location), ("set-cookie", cookie)]
                .map(|(name, value)| (name.to_string(), value.to_string()))
        };
        let old = headers("sid=1; Path=/; HttpOnly", "/notes/1");
        let new = headers("sid=2; Path=/; Secure", "/notes");
        let run = run(&[]);
        let fixed = HashSet::new();
        let mut found = Vec::new();
        compare_headers(&old, &new, &mut Values::new(&run, &run, &fixed), &mut found);
        assert_eq!(
            texts(found),
            [
                "cookie sid: 1 -> 2",
                "cookie sid httponly is gone",
                "cookie sid secure is new",
                "header location: /notes/1 -> /notes",
            ]
        );
    }

    const FIRST: Moment = Moment::Request(0);
    const SECOND: Moment = Moment::Request(1);

    fn run(transactions: &[(Moment, &[&str])]) -> Run {
        let answer = || Answer {
            status: Some(200),
            headers: Vec::new(),
            body: String::new(),
            not_saved: Vec::new(),
            made_up: Vec::new(),
        };
        let transaction = |(moment, statements): &(Moment, &[&str])| Transaction {
            moment: *moment,
            statements: statements.iter().map(|sql| statement(sql, &[])).collect(),
        };
        Run {
            answers: vec![answer(), answer()],
            times: Vec::new(),
            transactions: transactions.iter().map(transaction).collect(),
            openapi: None,
            followed: Default::default(),
            started: 0.0,
            seconds: 0.0,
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
            (FIRST, &["BEGIN", "SELECT 1", "COMMIT"]),
            (SECOND, &["SELECT 1"]),
        ]);
        let new = run(&[(FIRST, &["SELECT 2"]), (FIRST, &["SELECT 3"])]);
        assert_eq!(
            first_request(&old, &new, &HashSet::new()),
            ["-1x BEGIN", "-1x COMMIT", "+1x SELECT ?"]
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
}
