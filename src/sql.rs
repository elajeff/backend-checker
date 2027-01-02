use std::sync::LazyLock;

use regex::{Captures, Regex};

// Quoted names and text come first, so a comment or number inside them isn't taken for one.
static VALUES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?xs)
        (?<name> "[^"]*" | `[^`]*`)
        | (?<comment> /\*.*?\*/ | --[^\n]*)
        | \b[eE]'(?<escaped>(?:[^'\\]|''|\\.)*)'
        | '(?<text>(?:[^']|'')*)'
        | \$(?<parameter>\d+)
        | \b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b
        "#,
    )
    .unwrap()
});
static LISTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\s*\?(\s*,\s*\?)+\s*\)").unwrap());
static IN_LISTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bIN\s*\([^()]*\)").unwrap());
// Django, GORM and Sequelize name their savepoints differently in every run, and Django its cursors.
static NAMES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^((?:RELEASE |ROLLBACK TO )?SAVEPOINT|DECLARE|FETCH .*FROM|CLOSE) ("[^"]*"|\S+)"#)
        .unwrap()
});

/// The statement without its values, so the same query with another id counts as the same.
/// `None` for what a driver sends by itself: an empty statement, tidying up its prepared ones,
/// `SELECT 1` to see if a connection still works after a pause, or `SELECT QUOTE(...)`, which Django
/// asks SQLite in debug mode to write a statement down.
pub fn shape(sql: &str) -> Option<String> {
    let shape = VALUES.replace_all(sql, |found: &Captures| {
        if let Some(name) = found.name("name") {
            name.as_str().to_string()
        } else if found.name("comment").is_some() {
            " ".into()
        } else {
            "?".into()
        }
    });
    let shape = LISTS.replace_all(&shape, "(?)");
    let shape = shape.split_whitespace().collect::<Vec<_>>().join(" ");
    let shape = shape.trim_end_matches([';', ' ']);
    let by_driver = ["", "SELECT ?"].contains(&shape)
        || shape.starts_with("DEALLOCATE")
        || shape.starts_with("SELECT QUOTE(?)");
    (!by_driver).then(|| NAMES.replace(shape, "$1 ?").to_string())
}

/// The values that `shape` takes out, in the same order. The ones in an `IN` list are together.
pub fn values(sql: &str, parameters: &[String]) -> Vec<Vec<String>> {
    let value = |found: &Captures| {
        if found.name("name").is_some() || found.name("comment").is_some() {
            return None;
        }
        if let Some(text) = found.name("text").or(found.name("escaped")) {
            return Some(text.as_str().replace("''", "'"));
        }
        let parameter = found.name("parameter").and_then(|number| {
            parameters.get(number.as_str().parse::<usize>().ok()?.checked_sub(1)?)
        });
        Some(parameter.cloned().unwrap_or_else(|| found[0].to_string()))
    };
    let lists: Vec<_> = IN_LISTS.find_iter(sql).map(|list| list.range()).collect();
    let mut values = Vec::<Vec<String>>::new();
    let mut last_list = None;
    for found in VALUES.captures_iter(sql) {
        let Some(value) = value(&found) else { continue };
        let start = found.get(0).unwrap().start();
        let list = lists.iter().position(|list| list.contains(&start));
        match values.last_mut() {
            Some(values) if list.is_some() && list == last_list => values.push(value),
            _ => values.push(vec![value]),
        }
        last_list = list;
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_values() {
        let sql = "SELECT 'it''s', $2 FROM \"Tag 2\" WHERE id = $1 LIMIT 5 -- 7";
        assert_eq!(
            values(sql, &["a".into(), "b".into()]),
            [["it's"], ["b"], ["a"], ["5"]]
        );
        let sql = "SELECT 7 FROM a WHERE b IN ($1::UUID, $2::UUID) AND c IN (3)";
        assert_eq!(
            values(sql, &["a".into(), "b".into()]),
            [vec!["7"], vec!["a", "b"], vec!["3"]]
        );
    }

    #[test]
    fn takes_the_values_out() {
        let same = |sql: &str, expected: &str| assert_eq!(shape(sql).unwrap(), expected);
        same(
            "SELECT t1_0.id\n  FROM \"Tag 2\" t1_0 WHERE id = $1 AND n > 3.5;",
            "SELECT t1_0.id FROM \"Tag 2\" t1_0 WHERE id = ? AND n > ?",
        );
        same("SELECT id, 'it''s -- 5' -- note 7", "SELECT id, ?");
        same("SELECT id, 1 /*traceparent='00-ab'*/", "SELECT id, ?");
        same(
            "DELETE FROM a WHERE id IN (1, 2,$3)",
            "DELETE FROM a WHERE id IN (?)",
        );
        // A backslash only escapes something after an E.
        same(
            r"SELECT a = 'C:\', E'it\'s' FROM b WHERE c < 2.0e+30",
            "SELECT a = ?, ? FROM b WHERE c < ?",
        );
        same("SAVEPOINT \"s139872_x1\"", "SAVEPOINT ?");
        same("ROLLBACK TO SAVEPOINT sp1390;", "ROLLBACK TO SAVEPOINT ?");
        same(
            "DECLARE \"curs_1390\" CURSOR FOR SELECT id FROM a",
            "DECLARE ? CURSOR FOR SELECT id FROM a",
        );
        same(
            "FETCH FORWARD 50 FROM \"curs_1390\"",
            "FETCH FORWARD ? FROM ?",
        );
        assert_eq!(shape(" ; "), None);
        assert_eq!(shape("DEALLOCATE ALL"), None);
        assert_eq!(shape("SELECT 1"), None);
        assert_eq!(shape("SELECT QUOTE('a'), QUOTE(2)"), None);
    }
}
