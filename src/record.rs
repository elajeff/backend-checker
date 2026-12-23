use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tiny_http::{Header, Response, Server};
use ureq::http;

use crate::app::RunningApp;
use crate::checkout;
use crate::database::{DatabaseCopy, Source};
use crate::recording::{self, Exchange};
use crate::requests::Session;
use crate::settings::Settings;

/// Headers about one connection. The two sides of the recorder have their own.
const CONNECTION_HEADERS: [&str; 5] = [
    "accept-encoding",
    "connection",
    "content-length",
    "keep-alive",
    "transfer-encoding",
];

/// Passes requests on `port` to the app until Enter is pressed, then adds them to the settings.
pub fn record(config: &Path, port: u16) -> Result<()> {
    let settings = Settings::load(config)?;
    let folder = settings.folder(config)?;
    let _lock = checkout::lock(&folder)?;
    let server = Server::http(("127.0.0.1", port))
        .map_err(|error| anyhow!("can't listen on port {port}: {error}"))?;
    RunningApp::build(&settings.app, &folder)?;
    let database = settings.open_database(&folder)?;
    let database = database.as_ref();
    let exchanges = listen(&settings, database, &folder, &server, port)?;

    let mut recorded = Vec::new();
    let mut seen = HashSet::new();
    for exchange in exchanges.iter().filter(|exchange| !exchange.is_asset()) {
        if exchange.method != "GET" {
            seen.clear();
        } else if !seen.insert(exchange) {
            // Pages often load the same thing again. It only matters after a write.
            continue;
        }
        match recording::request(exchange) {
            Ok(request) => recorded.push((request, exchange)),
            Err(reason) => println!("left out {} {}: {reason}", exchange.method, exchange.path),
        }
    }
    if recorded.is_empty() {
        println!("Nothing to add.");
        return Ok(());
    }
    let (mut requests, exchanges): (Vec<_>, Vec<_>) = recorded.into_iter().unzip();
    let users = recording::find_users(&mut requests, &exchanges, &settings);

    println!("Sending them again to a new copy, to find tokens and ids that change.");
    let (copy, app) = start(&settings, database, &folder, "new")?;
    let mut session = send_existing(&settings, &app)?;
    session.users.extend(users.clone());
    let different = recording::save_changing(&mut requests, &exchanges, &mut session)?;
    let users = users.into_keys().map(|name| {
        let user = session.users[&name].clone();
        (name, user)
    });
    let added = recording::to_toml(&users.collect(), &requests);
    drop(app);
    drop(copy);
    let text = format!("{}\n{added}", fs::read_to_string(config)?);
    if let Err(error) = toml::from_str::<Settings>(&text) {
        return Err(anyhow!(
            "can't add this to {}: {error}\n{added}",
            config.display()
        ));
    }
    fs::write(config, text)?;
    println!("Added {} requests to {}.", requests.len(), config.display());
    if !different.is_empty() {
        println!("These got another status the second time:");
        for line in different {
            println!("  {line}");
        }
    }
    println!("They contain everything you typed, passwords too. Check before you commit it.");
    Ok(())
}

/// The copy has to be dropped after the app, which is connected to it.
pub fn start(
    settings: &Settings,
    database: Option<&Source>,
    folder: &Path,
    name: &str,
) -> Result<(Option<DatabaseCopy>, RunningApp)> {
    let copy = database.map(|source| source.copy(name)).transpose()?;
    let database = copy.as_ref().map(|copy| (copy.port, copy.name.as_str()));
    let app = RunningApp::start(&settings.app, folder, database, &BTreeMap::new())?;
    Ok((copy, app))
}

/// The recording goes after the requests that are already there, so it needs what they create.
fn send_existing<'a>(settings: &Settings, app: &'a RunningApp) -> Result<Session<'a>> {
    let mut session = Session::new(
        &app.url,
        settings.users.clone(),
        settings.app.answer_seconds,
    );
    for request in &settings.requests {
        for _ in 0..request.repeat {
            session.send(request)?;
        }
    }
    Ok(session)
}

fn listen(
    settings: &Settings,
    database: Option<&Source>,
    folder: &Path,
    server: &Server,
    port: u16,
) -> Result<Vec<Exchange>> {
    let (_copy, app) = start(settings, database, folder, "new")?;
    send_existing(settings, &app)?;

    println!("Recording on http://localhost:{port}. Press Enter to stop.");
    println!("If you're signed in, sign out first, so the recording has the login.");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .allow_non_standard_methods(true)
        .build()
        .into();
    // Pages send requests at the same time. The list is in the order they came in.
    let exchanges = Mutex::new(Vec::new());
    // Waits for requests that aren't finished when Enter is pressed.
    thread::scope(|scope| {
        scope.spawn(|| {
            for request in server.incoming_requests() {
                let index = {
                    let mut exchanges = exchanges.lock().unwrap();
                    exchanges.push(None);
                    exchanges.len() - 1
                };
                let (exchanges, agent, url) = (&exchanges, &agent, &app.url);
                scope.spawn(move || match pass_on(request, agent, url) {
                    Ok(exchange) => exchanges.lock().unwrap()[index] = Some(exchange),
                    Err(error) => eprintln!("not recorded: {error:#}"),
                });
            }
        });
        let stopped = io::stdin().read_line(&mut String::new());
        server.unblock();
        stopped
    })?;
    let exchanges = exchanges.into_inner().unwrap();
    Ok(exchanges.into_iter().flatten().collect())
}

fn pass_on(mut request: tiny_http::Request, agent: &ureq::Agent, url: &str) -> Result<Exchange> {
    let mut body = Vec::new();
    request.as_reader().read_to_end(&mut body)?;
    let method = request.method().to_string();
    let path = request.url().to_string();
    let headers: Vec<_> = request
        .headers()
        .iter()
        .map(|header| {
            let name = header.field.as_str().as_str().to_lowercase();
            (name, header.value.to_string())
        })
        .filter(|(name, _)| !CONNECTION_HEADERS.contains(&name.as_str()))
        .collect();

    let answer = forward(agent, url, &method, &path, &headers, &body);
    let (parts, answer) = match answer {
        Ok(answer) => answer,
        Err(error) => {
            let text = format!("backend-checker: {error:#}");
            request.respond(Response::from_string(text).with_status_code(502))?;
            return Err(error.context(format!("{method} {path}")));
        }
    };
    let mut response = Response::from_data(answer.clone()).with_status_code(parts.status.as_u16());
    for (name, value) in &parts.headers {
        if !CONNECTION_HEADERS.contains(&name.as_str())
            && let Ok(header) = Header::from_bytes(name.as_str(), value.as_bytes())
        {
            response.add_header(header);
        }
    }
    // A browser that has moved on closes the connection. The app still did the work.
    let _ = request.respond(response);

    let content_type = parts.headers.get("content-type");
    Ok(Exchange {
        method,
        path,
        headers,
        body,
        status: parts.status.as_u16(),
        answer_type: content_type
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into())
            .unwrap_or_default(),
        answer: String::from_utf8_lossy(&answer).into(),
        set_cookies: parts
            .headers
            .get_all("set-cookie")
            .iter()
            .map(|cookie| String::from_utf8_lossy(cookie.as_bytes()).into())
            .collect(),
    })
}

fn forward(
    agent: &ureq::Agent,
    url: &str,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(http::response::Parts, Vec<u8>)> {
    let mut builder = http::Request::builder()
        .method(method)
        .uri(format!("{url}{path}"));
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let response = if body.is_empty() && !["POST", "PUT", "PATCH"].contains(&method) {
        agent.run(builder.body(())?)?
    } else {
        agent.run(builder.body(body)?)?
    };
    let (parts, body) = response.into_parts();
    let mut answer = Vec::new();
    body.into_reader().read_to_end(&mut answer)?;
    Ok((parts, answer))
}
