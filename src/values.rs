use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;

use regex::{Captures, Match, Regex};

use crate::run::Run;

/// Two runs can be this far apart, in seconds, and a longer run gets its own length.
const SHORTEST_RUN: f64 = 60.0;

static CHANGING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?<id> [0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})
        | (?<time> (?<year>\d{4})[-.](?<month>\d\d)[-.](?<day>\d\d)(?<gap>[T\ _.-])
            (?<hour>\d\d)[:.-](?<minute>\d\d)([:.-](?<second>\d\d(\.\d+)?))?(?<zone>Z|[+-]\d\d(:?\d\d)?)?)
        | \b(?<packed>20\d\d[01]\d[0-3]\d[T_-]?[0-2]\d[0-5]\d[0-5]\d)Z?\b
        | \b(?<word_month>[A-Z][a-z]{2})[a-z]*\.?\ (?<word_day>\d\d?),\ (?<word_year>\d{4}),?\ (at\ )?
            (?<word_hour>\d\d?)(:(?<word_minute>\d\d))?(:(?<word_second>\d\d))?\s?(?<half>[AaPp])\.?[Mm]\b
        | (?<header_day>\d\d)\ (?<header_month>[A-Z][a-z]{2})\ (?<header_year>\d{4})\ (?<clock>\d\d:\d\d:\d\d)
        | eyJ[\w-]+\.(?<claims>[\w-]+)\.[\w-]+
        | :(?<signed>1[0-9A-Za-z]{5}):[\w-]{43}
        | \b(?<epoch>\d{10})(?<fraction>\d{3}|\d{6}|\.\d+)?\b
        ",
    )
    .unwrap()
});

/// Compares texts from two runs. Ids, times and signed tokens that are made during a run are
/// never the same twice, so they only have to fit together.
pub struct Values<'a> {
    /// Ids that two runs of the same version share. They come from the data or the code, so
    /// another version has to have the same ones.
    fixed: &'a HashSet<String>,
    /// New ids of one run, and the ids in their place in the other one. In both directions.
    pairs: [HashMap<String, String>; 2],
    /// When the first request of each run was sent.
    started: [f64; 2],
    longest: f64,
}

impl<'a> Values<'a> {
    pub fn new(old: &Run, new: &Run, fixed: &'a HashSet<String>) -> Self {
        Self {
            fixed,
            pairs: Default::default(),
            started: [old.started, new.started],
            longest: old.seconds.max(new.seconds).max(SHORTEST_RUN),
        }
    }

    pub fn same(&mut self, old: &str, new: &str) -> bool {
        let mut pairs = Vec::new();
        let same = self.fits(old, new, &mut pairs);
        if same {
            for (old, new) in pairs {
                self.pairs[0].insert(old.clone(), new.clone());
                self.pairs[1].insert(new, old);
            }
        }
        same
    }

    /// For one value, or the ones in an `IN` list. Their order has no meaning, and it can be another
    /// one in every run.
    pub fn same_list(&mut self, old: &[String], new: &[String]) -> bool {
        if let ([old], [new]) = (old, new) {
            return self.same(old, new);
        }
        let mut left: Vec<_> = new.iter().collect();
        let mut is_there = |value: &String| {
            let fits = |other: &&String| self.fits(value, other, &mut Vec::new());
            let equal = left.iter().position(|other| *other == value);
            let found = equal.or_else(|| left.iter().position(fits));
            found.map(|index| left.swap_remove(index)).is_some()
        };
        old.len() == new.len() && old.iter().all(&mut is_there)
    }

    fn fits(&self, old: &str, new: &str, pairs: &mut Vec<(String, String)>) -> bool {
        if old == new {
            return true;
        }
        let (mut old_end, mut new_end) = (0, 0);
        let parts = CHANGING.captures_iter(old).zip(CHANGING.captures_iter(new));
        for (old_part, new_part) in parts {
            let (a, b) = (old_part.get(0).unwrap(), new_part.get(0).unwrap());
            if old[old_end..a.start()] != new[new_end..b.start()]
                || !self.part_fits(&old_part, &new_part, pairs)
            {
                return false;
            }
            (old_end, new_end) = (a.end(), b.end());
        }
        old[old_end..] == new[new_end..]
    }

    fn part_fits(
        &self,
        old_part: &Captures,
        new_part: &Captures,
        pairs: &mut Vec<(String, String)>,
    ) -> bool {
        if old_part[0] == new_part[0] {
            return true;
        }
        let both = |name: &str| Some((old_part.name(name)?, new_part.name(name)?));
        if let Some((old, new)) = both("id") {
            return self.ids_fit(old, new, pairs);
        }
        if let Some((old, new)) = both("claims") {
            return match (decode(old.as_str()), decode(new.as_str())) {
                (Some(old), Some(new)) => self.fits(&old, &new, pairs),
                _ => false,
            };
        }
        let format = |found: &Captures| {
            let part = |name| found.name(name).map(|part| part.as_str().to_string());
            (part("gap"), part("zone"))
        };
        match (seconds(old_part), seconds(new_part)) {
            (Some(old), Some(new)) => {
                let apart = (old - self.started[0]) - (new - self.started[1]);
                format(old_part) == format(new_part) && apart.abs() < self.longest
            }
            _ => false,
        }
    }

    fn ids_fit(&self, old: Match, new: Match, pairs: &mut Vec<(String, String)>) -> bool {
        let (old, new) = (old.as_str().to_lowercase(), new.as_str().to_lowercase());
        if self.fixed.contains(&old) || self.fixed.contains(&new) {
            return old == new;
        }
        let known = |id: &String, other: &String, direction: usize| {
            self.pairs[direction]
                .get(id)
                .is_none_or(|pair| pair == other)
        };
        let fits = known(&old, &new, 0) && known(&new, &old, 1);
        if fits {
            pairs.push((old, new));
        }
        fits
    }
}

/// The ids two runs of the same version have in common.
pub fn shared_ids(first: &Run, second: &Run) -> HashSet<String> {
    let mut shared = &found(first) & &found(second);
    shared.retain(|text| {
        CHANGING
            .captures(text)
            .is_some_and(|found| found.name("id").is_some())
    });
    shared
}

/// Every id, time and token in the answers and statements.
fn found(run: &Run) -> HashSet<String> {
    let statements = run.transactions.iter().flat_map(|done| &done.statements);
    let sent = statements
        .flat_map(|statement| std::iter::once(&statement.sql).chain(&statement.parameters));
    let answers = run.answers.iter().map(|answer| &answer.body);
    answers
        .chain(sent)
        .flat_map(|text| CHANGING.find_iter(text))
        .map(|found| found.as_str().to_lowercase())
        .collect()
}

/// Tells what was made during a check from what was in the data or the code.
pub struct Made {
    /// Ids and times that two runs of the same version share.
    shared: HashSet<String>,
    started: f64,
}

impl Made {
    pub fn new(first: &Run, second: &Run, new: &Run) -> Self {
        Self {
            shared: &found(first) & &found(second),
            started: new.started,
        }
    }

    /// The text with a `*` for each id, time and signature that's another one in every check.
    pub fn without(&self, text: &str) -> String {
        const DAY: f64 = 86400.0;
        self.without_until(text, DAY)
    }

    /// Times that are further away from the start than `longest` stay.
    fn without_until(&self, text: &str, longest: f64) -> String {
        let change = |found: &Captures| {
            if let Some(claims) = found.name("claims") {
                // Mostly they end some days from now.
                let claims = decode(claims.as_str()).unwrap_or_default();
                return self.without_until(&claims, f64::MAX);
            }
            let is_recent =
                || seconds(found).is_none_or(|time| (time - self.started).abs() < longest);
            let is_made = !self.shared.contains(&found[0].to_lowercase())
                && (found.name("id").is_some() || is_recent());
            if is_made { "*" } else { &found[0] }.to_string()
        };
        CHANGING.replace_all(text, change).into_owned()
    }
}

/// The text with a `*` for everything that can be different in every run.
pub fn masked(text: &str) -> String {
    CHANGING.replace_all(text, "*").into_owned()
}

/// Seconds since 1970. The zone is left out, since both sides have the same one.
fn seconds(found: &Captures) -> Option<f64> {
    let number = |name: &str| found.name(name)?.as_str().parse::<f64>().ok();
    if let Some(epoch) = number("epoch") {
        return Some(epoch);
    }
    // Django signs values such as sessions with the time in base 62: `e30:1xfwf3:<signature>`.
    if let Some(signed) = found.name("signed") {
        const DIGITS: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let mut digits = signed.as_str().chars();
        return digits.try_fold(0.0, |time, digit| {
            Some(time * 62.0 + DIGITS.find(digit)? as f64)
        });
    }
    let month = |name: &str| {
        const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
        Some(MONTHS.find(&found[name])? / 3 + 1)
    };
    let usual = |text: String| seconds(&CHANGING.captures(&text)?);
    if let Some(packed) = found.name("packed") {
        let digits = packed.as_str().replace(['T', '_', '-'], "");
        let (date, time) = digits.split_at(8);
        let (year, month, day) = (&date[..4], &date[4..6], &date[6..]);
        let (hour, minute, second) = (&time[..2], &time[2..4], &time[4..]);
        return usual(format!("{year}-{month}-{day} {hour}:{minute}:{second}"));
    }
    if let Some(half) = found.name("half") {
        let (year, month, day) = (
            &found["word_year"],
            month("word_month")?,
            number("word_day")?,
        );
        let is_afternoon = half.as_str().eq_ignore_ascii_case("p");
        let hour = number("word_hour")? % 12.0 + if is_afternoon { 12.0 } else { 0.0 };
        let minute = number("word_minute").unwrap_or_default();
        let second = number("word_second").unwrap_or_default();
        return usual(format!(
            "{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
        ));
    }
    if let Some(clock) = found.name("clock") {
        let (year, month, day) = (
            &found["header_year"],
            month("header_month")?,
            &found["header_day"],
        );
        return usual(format!("{year}-{month:02}-{day} {}", clock.as_str()));
    }
    let (year, month, day) = (number("year")?, number("month")?, number("day")?);
    // Counted from March, so the leap day is the last one of the year.
    let (year, month) = match month < 3.0 {
        true => (year - 1.0, month + 9.0),
        false => (year, month - 3.0),
    };
    let leap_days = (year / 4.0).floor() - (year / 100.0).floor() + (year / 400.0).floor();
    let days = year * 365.0 + leap_days + ((153.0 * month + 2.0) / 5.0).floor() + day - 719469.0;
    let minutes = number("hour")? * 60.0 + number("minute")?;
    Some(days * 86400.0 + minutes * 60.0 + number("second").unwrap_or_default())
}

/// Something that isn't a text, by its size and a short number made from the content.
pub fn summary(bytes: &[u8]) -> String {
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    format!("{} bytes, {:08x}", bytes.len(), hash.finish() as u32)
}

/// Reads a text in base64, such as the claims of a signed token. Those have no padding.
pub fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let (mut bits, mut count) = (0_u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            _ => 63,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIA: &str = "11111111-1f7e-4c8e-9d43-0c9a5b8f2a11";
    const OLA: &str = "22222222-1f7e-4c8e-9d43-0c9a5b8f2a11";
    const NEW: [&str; 4] = [
        "aaaaaaaa-1f7e-4c8e-9d43-0c9a5b8f2a11",
        "bbbbbbbb-1f7e-4c8e-9d43-0c9a5b8f2a11",
        "cccccccc-1f7e-4c8e-9d43-0c9a5b8f2a11",
        "dddddddd-1f7e-4c8e-9d43-0c9a5b8f2a11",
    ];

    fn values(fixed: &HashSet<String>) -> Values<'_> {
        Values {
            fixed,
            pairs: Default::default(),
            // 10:00:00 and 10:00:05 on 2026-12-22
            started: [1_797_933_600.0, 1_797_933_605.0],
            longest: SHORTEST_RUN,
        }
    }

    #[test]
    fn tells_a_wrong_id_from_a_new_one() {
        let fixed = [RIA, OLA].map(String::from).into();
        let mut values = values(&fixed);
        assert!(!values.same(RIA, OLA));
        assert!(!values.same(NEW[0], RIA));
        // Two new notes, one after the other.
        assert!(values.same(NEW[0], NEW[2]));
        assert!(values.same(&format!("note {}", NEW[1]), &format!("note {}", NEW[3])));
        assert!(values.same(NEW[0], NEW[2]));
        assert!(!values.same(NEW[0], NEW[3]));
        assert!(!values.same(NEW[1], NEW[2]));
    }

    #[test]
    fn compares_times_with_the_start_of_the_run() {
        let fixed = HashSet::new();
        let mut values = values(&fixed);
        assert!(values.same("2026-12-22T10:00:01.123Z", "2026-12-22T10:00:06Z"));
        assert!(values.same("1797933601", "1797933606"));
        // A cookie that expires. The weekday isn't part of it.
        assert!(values.same("22 Dec 2026 10:00:01 GMT", "22 Dec 2026 10:00:06 GMT"));
        assert!(!values.same("22 Dec 2026 10:00:01 GMT", "22 Jan 2027 10:00:06 GMT"));
        assert!(values.same("1797933601123", "1797933606123"));
        // In an address, a file name and a page made with Django.
        assert!(values.same("/web/20261222100001/", "/web/20261222100006/"));
        assert!(values.same("a_2026-12-22_10-00-01.csv", "a_2026-12-22_10-00-06.csv"));
        assert!(values.same("Dec. 22, 2026, 10 a.m.", "Dec. 22, 2026, 10:01 a.m."));
        assert!(!values.same("Dec. 22, 2026, 10 a.m.", "Dec. 22, 2026, 10 p.m."));
        // A deadline 6 hours from now, and then 24.
        assert!(!values.same("2026-12-22 16:00:01", "2026-12-23 10:00:06"));
        // Written in another way.
        assert!(!values.same("2026-12-22T10:00:01Z", "2026-12-22T10:00:06+00:00"));
        // From the data.
        assert!(!values.same("2026-01-02T10:00:00Z", "2026-01-03T10:00:00Z"));
        assert!(!values.same("2026-01-02", "2026-01-03"));
    }

    #[test]
    fn leaves_out_what_a_check_made() {
        let made = Made {
            shared: [RIA, "2026-12-22t09:30:00z"].map(String::from).into(),
            started: 1_797_933_600.0,
        };
        let text = format!("{RIA} 2026-12-22T09:30:00Z 2027-06-01T00:00:00Z");
        assert_eq!(made.without(&text), text);
        let text = format!("{} 2026-12-22T10:00:01Z {}", NEW[0], NEW[1]);
        assert_eq!(made.without(&text), "* * *");
        // {"sub":"1","exp":1797937200}
        let token = "eyJhbGci.eyJzdWIiOiIxIiwiZXhwIjoxNzk3OTM3MjAwfQ.c2lnbmF0dXJl";
        assert_eq!(made.without(token), r#"{"sub":"1","exp":*}"#);
    }

    #[test]
    fn compares_what_a_signed_token_says() {
        let fixed = HashSet::new();
        let mut values = values(&fixed);
        // {"sub":"1","exp":1797937200}, {"sub":"1","exp":1797937205} and {"sub":"2","exp":1797937205}
        let token = |claims: &str, signature: &str| format!("eyJhbGci.{claims}.{signature}");
        let old = token("eyJzdWIiOiIxIiwiZXhwIjoxNzk3OTM3MjAwfQ", "c2ln");
        let new = token("eyJzdWIiOiIxIiwiZXhwIjoxNzk3OTM3MjA1fQ", "b3Ro");
        let other = token("eyJzdWIiOiIyIiwiZXhwIjoxNzk3OTM3MjA1fQ", "b3Ro");
        assert!(values.same(&old, &new));
        assert!(!values.same(&old, &other));

        // {"user":1}, twice, and {"user":2}, from Django
        let old = "eyJ1c2VyIjoxfQ:1xfwf3:_yUcxugkChbsfOu1f4Tw64C2Qq5fWyf_LeZ6F5u-QtU";
        let new = "eyJ1c2VyIjoxfQ:1xfwf8:nFwIoMCGviOPzkMiNghg-FBUFcPZ7nAgFu8xu5Zns_8";
        let other = "eyJ1c2VyIjoyfQ:1xfwf8:rcYNp_hU0f0sybiwX63ZQIBWHkh7Zg8v0hyknJ0MzTw";
        assert!(values.same(old, new));
        assert!(!values.same(old, other));
    }
}
