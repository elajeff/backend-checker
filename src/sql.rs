use std::sync::LazyLock;

use regex::{Captures, Regex};

// Quoted names and text come first, so a comment or number inside them isn't taken for one.
static VALUES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?xs)
        (?<name> "[^"]*")
        | (?<comment> /\*.*?\*/ | --[^\n]*)
        | [eE]?'(?:[^'\\]|''|\\.)*'
        | \$\d+
        | \b\d+(?:\.\d+)?\b
        "#,
    )
    .unwrap()
});
static LISTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\s*\?(\s*,\s*\?)+\s*\)").unwrap());

/// The statement without its values, so the same query with another id counts as the same.
/// `None` for an empty statement or a driver tidying up its prepared statements.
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
    (!shape.is_empty() && !shape.starts_with("DEALLOCATE")).then(|| shape.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_values_out() {
        let same = |sql: &str, expected: &str| assert_eq!(shape(sql).unwrap(), expected);
        same(
            "SELECT t1_0.id\n  FROM \"Tag 2\" t1_0 WHERE id = $1 AND n > 3.5;",
            "SELECT t1_0.id FROM \"Tag 2\" t1_0 WHERE id = ? AND n > ?",
        );
        same("SELECT 'it''s -- 5' -- note 7", "SELECT ?");
        same("SELECT 1 /*traceparent='00-ab'*/", "SELECT ?");
        same(
            "DELETE FROM a WHERE id IN (1, 2,$3)",
            "DELETE FROM a WHERE id IN (?)",
        );
        assert_eq!(shape(" ; "), None);
        assert_eq!(shape("DEALLOCATE ALL"), None);
    }
}
