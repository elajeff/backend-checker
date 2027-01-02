use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde_json::Value;

use crate::compare::{Difference, Kind, change, cut};
use crate::requests::Answer;
use crate::values::{self, Values};

/// What's different in the answers to the same request.
pub fn compare(old: &Answer, new: &Answer, values: &mut Values) -> Vec<Difference> {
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
    headers(&old.headers, &new.headers, values, &mut found);
    found.extend(bodies(&old.body, &new.body, values));
    found
}

/// Field by field if both are JSON.
pub fn bodies(old: &str, new: &str, values: &mut Values) -> Vec<Difference> {
    let mut found = Vec::new();
    // In a fixed order, since equal changes are only grouped if they're listed the same way.
    let parsed = |body: &str| {
        serde_json::from_str(body).map(|mut body: Value| {
            body.sort_all_objects();
            body
        })
    };
    let (old, new) = match (parsed(old), parsed(new)) {
        (Ok(old), Ok(new)) => (old, new),
        _ => (old.into(), new.into()),
    };
    json("", &old, &new, values, &mut found);
    found
}

type Headers = BTreeMap<String, String>;

fn headers(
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
        let whole = |headers: &Headers| headers.get(place).cloned().unwrap_or_default();
        found.push(Difference {
            kind: Kind::Header,
            ..Difference::new(place, change, format!("{place}{change}{value}"))
                .with_values(&whole(&old), &whole(&new))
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

fn json(path: &str, old: &Value, new: &Value, values: &mut Values, found: &mut Vec<Difference>) {
    let inside = |key: &str| match path {
        "" => key.to_string(),
        _ => format!("{path}.{key}"),
    };
    let name = if path.is_empty() { "answer" } else { path };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (key, value) in old {
                match new.get(key) {
                    Some(other) => json(&inside(key), value, other, values, found),
                    None => {
                        let text = format!("{} is gone, was {}", inside(key), short(value));
                        let gone = Difference::new(&inside(key), " is gone", text);
                        found.push(gone.with_values(&value.to_string(), ""));
                    }
                }
            }
            for (key, value) in new.iter().filter(|(key, _)| !old.contains_key(*key)) {
                let text = format!("{} is new: {}", inside(key), short(value));
                let added = Difference::new(&inside(key), " is new", text);
                found.push(added.with_values("", &value.to_string()));
            }
        }
        (Value::Array(old), Value::Array(new)) => lists(path, old, new, values, found),
        // A file such as a PDF isn't a text, and its parts are in other places every time.
        (Value::String(old), Value::String(new)) if !old.contains(char::REPLACEMENT_CHARACTER) => {
            texts(name, old, new, values, found)
        }
        _ if !values.same(&old.to_string(), &new.to_string()) => {
            let (old, new) = (old.to_string(), new.to_string());
            let text = format!("{name}: {}", change(&old, &new));
            found.push(Difference::new(name, "", text).with_values(&old, &new));
        }
        _ => {}
    }
}

/// Line by line, and tag by tag in a page. As one value, a page with a form token that's different
/// every time would hide every change to the rest of it.
fn texts(name: &str, old: &str, new: &str, values: &mut Values, found: &mut Vec<Difference>) {
    if values.same(old, new) {
        return;
    }
    let (old, new) = (pieces(old), pieces(new));
    for (old_range, new_range) in aligned(&old, &new) {
        let one_by_one = old_range.len() == new_range.len();
        let parts: Vec<_> = match one_by_one {
            true => old_range
                .zip(new_range)
                .map(|(at, other)| (Some(at), old[at].to_string(), new[other].to_string()))
                .collect(),
            false => vec![(None, old[old_range].concat(), new[new_range].concat())],
        };
        for (at, old, new) in parts {
            if values.same(&old, &new) {
                continue;
            }
            let (old, new) = (Value::from(old).to_string(), Value::from(new).to_string());
            let text = format!("{name}: {}", change(&old, &new));
            found.push(Difference {
                at,
                ..Difference::new(name, "", text).with_values(&old, &new)
            });
        }
    }
}

fn pieces(text: &str) -> Vec<&str> {
    let lines = text.split_inclusive('\n');
    let mut pieces = Vec::new();
    for mut line in lines {
        while let Some(tag) = line
            .char_indices()
            .skip(1)
            .find(|(_, letter)| *letter == '<')
        {
            let (piece, rest) = line.split_at(tag.0);
            pieces.push(piece);
            line = rest;
        }
        pieces.push(line);
    }
    pieces
}

/// The positions of the pieces that belong together: each one that's in both texts, and what's
/// between two of those.
fn aligned(old: &[&str], new: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    // Above this it would take too much time and memory.
    const MOST_PAIRS: usize = 4_000_000;
    let masked =
        |pieces: &[&str]| -> Vec<_> { pieces.iter().map(|text| values::masked(text)).collect() };
    let (left, right) = (masked(old), masked(new));
    let same = |(old, new): &(&String, &String)| old == new;
    let start = left.iter().zip(&right).take_while(same).count();
    let after_start = left[start..].iter().rev().zip(right[start..].iter().rev());
    let end = after_start.take_while(same).count();
    let (old_end, new_end) = (left.len() - end, right.len() - end);
    let (rows, columns) = (old_end - start, new_end - start);

    let mut pairs: Vec<_> = (0..start).map(|at| (at, at)).collect();
    if rows * columns <= MOST_PAIRS {
        // How many pieces can still be paired from each position on.
        let mut longest = vec![vec![0u32; columns + 1]; rows + 1];
        for row in (0..rows).rev() {
            for column in (0..columns).rev() {
                longest[row][column] = match left[start + row] == right[start + column] {
                    true => longest[row + 1][column + 1] + 1,
                    false => longest[row + 1][column].max(longest[row][column + 1]),
                };
            }
        }
        let (mut row, mut column) = (0, 0);
        while row < rows && column < columns {
            if left[start + row] == right[start + column] {
                pairs.push((start + row, start + column));
                (row, column) = (row + 1, column + 1);
            } else if longest[row + 1][column] >= longest[row][column + 1] {
                row += 1;
            } else {
                column += 1;
            }
        }
    }
    pairs.extend((0..end).map(|at| (old_end + at, new_end + at)));

    let mut ranges = Vec::new();
    let (mut old_at, mut new_at) = (0, 0);
    for (row, column) in pairs.into_iter().chain([(old.len(), new.len())]) {
        if row > old_at || column > new_at {
            ranges.push((old_at..row, new_at..column));
        }
        if row < old.len() {
            ranges.push((row..row + 1, column..column + 1));
        }
        (old_at, new_at) = (row + 1, column + 1);
    }
    ranges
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

fn lists(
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
        json(&inside(old.index), old.value, new.value, values, found);
        false
    });
    if same_length && !moved {
        for (old, new) in gone.iter().zip(added) {
            json(&inside(old.index), old.value, new.value, values, found);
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
    let whole = |items: &[Item]| {
        let items: Vec<_> = items.iter().map(|item| item.text.whole.as_str()).collect();
        items.join(", ")
    };
    let values = [whole(&gone), whole(&added)];
    for (what, items) in [("gone", gone), ("new", added)] {
        if !items.is_empty() {
            text += &format!(", {what}: {}", first_items(&items));
        }
    }
    found.push(Difference::new(name, "", text).with_values(&values[0], &values[1]));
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

fn short(value: &Value) -> String {
    cut(&value.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::run::Run;

    fn differences(old: Answer, new: Answer) -> Vec<String> {
        let (run, fixed) = (Run::default(), HashSet::new());
        let found = compare(&old, &new, &mut Values::new(&run, &run, &fixed));
        found.into_iter().map(|found| found.text).collect()
    }

    fn bodies(old: &str, new: &str) -> Vec<String> {
        let answer = |body: &str| Answer {
            status: Some(200),
            body: body.into(),
            ..Answer::default()
        };
        differences(answer(old), answer(new))
    }

    #[test]
    fn names_the_fields_that_changed() {
        assert_eq!(
            bodies(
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
            bodies("[1,2,3]", "[2,3]"),
            ["answer: 3 -> 2 items, gone: 1"]
        );
        assert_eq!(
            bodies("[1,2]", "[2,3,4,5]"),
            ["answer: 2 -> 4 items, gone: 1, new: 3, 4 and 1 more"]
        );
        // The first item changed too.
        assert_eq!(
            bodies(
                r#"[{"id":1,"a":1},{"a":1,"by":{"id":3},"id":2}]"#,
                r#"[{"id":1,"a":2}]"#
            ),
            [
                "0.a: 1 -> 2",
                r#"answer: 2 -> 1 items, gone: {"id":2,"a":1}"#
            ]
        );
        assert_eq!(
            bodies("[1,2,3]", "[2,3,4]"),
            ["answer: 3 -> 3 items, gone: 1, new: 4"]
        );
        assert_eq!(
            bodies("<p>old</p>", "<p>new</p>"),
            [r#"answer: "<p>old" -> "<p>new""#]
        );
        assert_eq!(
            bodies("%PDF \u{fffd}\n1\n2", "%PDF \u{fffd}\n3\n4").len(),
            1
        );
        let long = "a line of code, ".repeat(10);
        assert_eq!(
            bodies(&format!("{long}cost 10"), &format!("{long}cost 13")),
            [r#"answer: ...line of code, cost 10" -> ...line of code, cost 13""#]
        );
    }

    #[test]
    fn tells_a_new_order_from_changed_items() {
        let pets = r#"{"pets":[{"id":1,"visits":["a","b"]},{"id":2,"visits":[]}]}"#;
        assert_eq!(
            bodies(
                pets,
                r#"{"pets":[{"id":2,"visits":[]},{"id":1,"visits":["b","a"]}]}"#
            ),
            [
                "pets.0.visits: the items are in another order",
                "pets: the items are in another order"
            ]
        );
        assert_eq!(
            bodies(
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
        let answer = |cookie: &str, location: &str| {
            let headers = [("location", location), ("set-cookie", cookie)];
            Answer {
                status: Some(200),
                headers: headers
                    .map(|(name, value)| (name.into(), value.into()))
                    .into(),
                ..Answer::default()
            }
        };
        assert_eq!(
            differences(
                answer("sid=1; Path=/; HttpOnly", "/notes/1"),
                answer("sid=2; Path=/; Secure", "/notes")
            ),
            [
                "cookie sid: 1 -> 2",
                "cookie sid httponly is gone",
                "cookie sid secure is new",
                "header location: /notes/1 -> /notes",
            ]
        );
    }
}
