use std::path::Path;

use anyhow::Result;
use regex::Regex;

use super::above;
use super::database::{Variables, login, spring_settings, variables};
use crate::app::is_used;
use crate::settings::Settings;

/// Gets the databases of the versions if the app's own Redis is on another machine.
const LOCAL: &str = "redis://localhost:6379";

/// The project's Redis, and the variables that point the app to the one of a version.
pub struct Redis {
    pub url: String,
    pub port: u16,
    pub env: Variables,
    pub is_online: bool,
}

/// For settings without a `[redis]`. What one version caches there can hide a change in another.
pub fn warn_if_shared(settings: &Settings, folder: &Path) -> Result<Option<String>> {
    if settings.redis.is_some() {
        return Ok(None);
    }
    let Some(redis) = find(folder, &above(folder)?)? else {
        return Ok(None);
    };
    let mut names = redis.env.keys();
    if names.any(|name| settings.app.env.contains_key(name)) {
        return Ok(None);
    }
    let env = toml::to_string(&redis.env)?.replace('\n', "\n  ");
    Ok(Some(format!(
        "\
Every version uses the app's own Redis, so one can answer with what another one cached, and a \
change doesn't show. Add this to the settings, with a Redis on this machine:

  [app.env]
  {env}
  [redis]
  url = \"{}\"",
        redis.url
    )))
}

/// Looks in the files the app reads the address from. None if nothing runs there, since then there's
/// nothing to share.
pub fn find(folder: &Path, above: &[String]) -> Result<Option<Redis>> {
    let variables = variables(folder, above);
    let found = in_urls(&variables).or_else(|| in_several_variables(&variables));
    let found = match found {
        Some(redis) => Some(redis),
        None => in_spring_settings(&spring_settings(folder)?),
    };
    Ok(found.filter(|redis| redis.is_online || is_used(redis.port)))
}

/// The variables can have different names and databases, such as one for a queue.
fn in_urls(variables: &Variables) -> Option<Redis> {
    let address = r"^(rediss?)://([^@/]*@)?(\[::1\]|[^:/?]+)(?::(\d+))?(/\d+)?(?:\?.*)?$";
    let address = Regex::new(address).unwrap();
    let urls = variables.iter();
    let mut urls = urls.filter_map(|(name, url)| Some((name, address.captures(url)?)));
    let mut redis: Option<Redis> = None;
    for (name, parts) in &mut urls {
        let part = |index| parts.get(index).map_or("", |part| part.as_str());
        let redis = redis.get_or_insert_with(|| {
            let port = part(4).parse().unwrap_or(6379);
            Redis::new(&parts[3], &parts[1] == "rediss", port, part(2))
        });
        let user = if redis.is_online { "" } else { part(2) };
        let copy = format!("redis://{user}127.0.0.1:{{redis_port}}{}", part(5));
        redis.env.insert(name.clone(), copy);
    }
    redis
}

/// Such as `REDIS_HOST` and `REDIS_PORT`.
fn in_several_variables(variables: &Variables) -> Option<Redis> {
    let start = variables.keys().find_map(|name| {
        let start = name.strip_suffix("HOST").or(name.strip_suffix("PORT"))?;
        start.contains("REDIS").then_some(start)
    })?;
    let value = |end: &str| variables.get(&format!("{start}{end}"));
    let host = value("HOST").map_or("localhost", String::as_str);
    let port = value("PORT").and_then(|port| port.parse().ok());
    let user = value("PASSWORD").filter(|password| !password.is_empty());
    let user = user.map_or(String::new(), |password| {
        login(value("USERNAME").map_or("", String::as_str), password)
    });
    let mut redis = Redis::new(host, false, port.unwrap_or(6379), &user);
    let mut set = |end: &str, value: &str| redis.env.insert(format!("{start}{end}"), value.into());
    set("PORT", "{redis_port}");
    if redis.is_online {
        set("HOST", "127.0.0.1");
        set("PASSWORD", "");
    }
    Some(redis)
}

fn in_spring_settings(texts: &[String]) -> Option<Redis> {
    let line = Regex::new(r"(?m)^\s*(spring\.(data\.)?)?redis[:.]").unwrap();
    texts.iter().find(|text| line.is_match(text))?;
    let mut redis = Redis::new("localhost", false, 6379, "");
    // The second one is for Spring Boot 2. The app ignores the one it doesn't know.
    for start in ["SPRING_DATA_REDIS_", "SPRING_REDIS_"] {
        redis.env.insert(format!("{start}HOST"), "127.0.0.1".into());
        redis
            .env
            .insert(format!("{start}PORT"), "{redis_port}".into());
    }
    Some(redis)
}

impl Redis {
    fn new(host: &str, is_encrypted: bool, port: u16, user: &str) -> Self {
        let is_online = is_encrypted || !["localhost", "127.0.0.1", "[::1]"].contains(&host);
        let (url, port) = match is_online {
            true => (LOCAL.into(), 6379),
            false => (format!("redis://{user}localhost:{port}"), port),
        };
        Self {
            url,
            port,
            env: Variables::new(),
            is_online,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(variables: &[(&str, &str)]) -> (String, String) {
        let pairs = variables.iter();
        let variables = pairs.map(|(name, value)| (name.to_string(), value.to_string()));
        let variables = variables.collect();
        let redis = in_urls(&variables).or_else(|| in_several_variables(&variables));
        let redis = redis.unwrap();
        let env = redis.env.iter();
        let env: Vec<_> = env.map(|(name, value)| format!("{name}={value}")).collect();
        (redis.url, env.join(" "))
    }

    #[test]
    fn points_every_variable_to_the_version() {
        let urls = [
            ("CELERY_BROKER_URL", "redis://:pw@localhost:6380/1"),
            ("REDIS_URL", "redis://:pw@localhost:6380"),
        ];
        let env = "CELERY_BROKER_URL=redis://:pw@127.0.0.1:{redis_port}/1 \
                   REDIS_URL=redis://:pw@127.0.0.1:{redis_port}";
        assert_eq!(
            found(&urls),
            ("redis://:pw@localhost:6380".into(), env.into())
        );

        let parts = [
            ("REDIS_HOST", "localhost"),
            ("REDIS_PORT", "6380"),
            ("REDIS_PASSWORD", "a@b"),
        ];
        let env = "REDIS_PORT={redis_port}";
        assert_eq!(
            found(&parts),
            ("redis://:a%40b@localhost:6380".into(), env.into())
        );
    }

    #[test]
    fn leaves_a_login_from_another_machine_out() {
        let url = [(
            "REDIS_URL",
            "rediss://default:pw@eu1.upstash.io:6379/0?ssl_cert_reqs=none",
        )];
        let env = "REDIS_URL=redis://127.0.0.1:{redis_port}/0";
        assert_eq!(found(&url), (LOCAL.into(), env.into()));
        let parts = [("CACHE_REDIS_PORT", "6379")];
        let env = "CACHE_REDIS_PORT={redis_port}";
        assert_eq!(found(&parts), (LOCAL.into(), env.into()));
        let parts = [("REDIS_HOST", "redis"), ("REDIS_PASSWORD", "pw")];
        let env = "REDIS_HOST=127.0.0.1 REDIS_PASSWORD= REDIS_PORT={redis_port}";
        assert_eq!(found(&parts), (LOCAL.into(), env.into()));
    }
}
