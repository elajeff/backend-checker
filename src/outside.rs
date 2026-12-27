//! Stands in for the services an app calls, such as Stripe, so a check doesn't pay or send anything.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

use anyhow::Result;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::PrivateKeyDer;
use rustls::server::{Acceptor, ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Map, Value, json};
use ureq::tls::{RootCerts, TlsConfig};

use crate::log::{Kind, Log, Statement, Transaction};
use crate::mail::{self, End};
use crate::proxy::Proxy;
use crate::requests::passing_on;
use crate::settings::App;
use crate::{record, recording, values};

/// Methods that only read, so these calls go through.
const READS: [&str; 3] = ["GET", "HEAD", "OPTIONS"];

/// How long a service can take to answer.
const LONGEST_CALL: Duration = Duration::from_secs(120);

/// The parts of a call's address that belong to a language model or something like it.
const AI_SERVICES: [&str; 17] = [
    "ai-gateway.vercel.sh",
    "api.anthropic.com",
    "api.cohere.com",
    "api.deepseek.com",
    "api.fireworks.ai",
    "api.groq.com",
    "api.mistral.ai",
    "api.openai.com",
    "api.perplexity.ai",
    "api.replicate.com",
    "api.together.xyz",
    "api.voyageai.com",
    "api.x.ai",
    "generativelanguage.googleapis.com",
    "openai.azure.com",
    "openrouter.ai",
    "router.huggingface.co",
];

/// Where web calls go. On other ports there can be anything, such as a database.
const WEB_PORTS: [u16; 2] = [80, 443];

/// Where emails go. 1025 is for programs such as Mailpit, which show emails instead of sending them.
const MAIL_PORTS: [u16; 5] = [25, 587, 1025, 2525, 2587];
/// The same, but encrypted from the start.
const ENCRYPTED_MAIL_PORTS: [u16; 2] = [465, 2465];

/// Python and Java don't send an email if they have a login and the server doesn't take one.
/// Nodemailer doesn't if the server takes one and the login is empty, as it is with Mailpit.
const LOGIN: &[&str] = &["AUTH PLAIN LOGIN"];
const NO_LOGIN: &[&str] = &[];

/// Listens for the calls of one app. `hold.js` and `hold.py` send them here.
pub struct Outside {
    /// The port to connect to in place of one on another computer.
    pub elsewhere: BTreeMap<u16, u16>,
    /// In place of one on any computer, this one too.
    pub anywhere: BTreeMap<u16, u16>,
    pub anywhere_in_node: BTreeMap<u16, u16>,
    /// A proxy for apps that can be told to use one, with HTTP or SOCKS 5.
    pub proxy: u16,
    /// The app has to trust this one, in PEM. It signs the ones for the services.
    pub certificate: String,
    /// It and the usual ones, as a file for Java.
    pub trust_store: Vec<u8>,
}

struct Services {
    let_through: Vec<String>,
    save_answers: Vec<String>,
    /// Has a file for each saved one, as the service sent it.
    answers: PathBuf,
    log: Log,
    agent: ureq::Agent,
    encryption: Arc<ServerConfig>,
}

struct Call {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Outside {
    /// Calls to the hosts in `let_through` reach them, and so do the ones that only read. `answers` is
    /// the folder for the ones to save.
    pub fn start(app: &App, answers: PathBuf, log: &Log) -> Result<Self> {
        let issuer = Issuer::new()?;
        let certificate = issuer.0.pem();
        let trust_store = trust_store(issuer.0.der());
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut encryption = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(issuer));
        encryption.alpn_protocols = vec![b"http/1.1".to_vec()];
        let services = Arc::new(Services {
            let_through: app.let_through.clone(),
            save_answers: app.save_answers.clone(),
            answers,
            log: log.clone(),
            agent: passing_on(LONGEST_CALL)
                .tls_config(
                    // A company can have its own on every computer.
                    TlsConfig::builder()
                        .root_certs(RootCerts::PlatformVerifier)
                        .build(),
                )
                .build()
                .into(),
            encryption: Arc::new(encryption),
        });
        let instead_of = |ports: &[u16], to: u16| -> BTreeMap<_, _> {
            ports.iter().map(|port| (*port, to)).collect()
        };
        let take_emails = |offers| -> Result<BTreeMap<u16, u16>> {
            let [plain, encrypted] = [0; 2].map(|_| Arc::clone(&services));
            let plain = Proxy::listen(move |client| plain.receive_mail(client, offers))?;
            let encrypted = Proxy::listen(move |client| {
                encrypted.receive_encrypted_mail(client, offers, true)
            })?;
            let mut ports = instead_of(&MAIL_PORTS, plain.port);
            ports.extend(instead_of(&ENCRYPTED_MAIL_PORTS, encrypted.port));
            Ok(ports)
        };
        let [web, any] = [0; 2].map(|_| Arc::clone(&services));
        let web = Proxy::listen(move |client| web.connect(client))?;
        let proxy = Proxy::listen(move |client| any.relay(client))?;
        Ok(Self {
            elsewhere: instead_of(&WEB_PORTS, web.port),
            anywhere: take_emails(LOGIN)?,
            anywhere_in_node: take_emails(NO_LOGIN)?,
            proxy: proxy.port,
            certificate,
            trust_store,
        })
    }
}

impl Services {
    /// Finds out where a connection to the proxy should go to, and takes it if it's for us.
    fn relay(&self, mut client: TcpStream) -> io::Result<()> {
        const SOCKS: u8 = 5;
        client.set_nodelay(true)?;
        let mut first = [0];
        client.peek(&mut first)?;
        let is_socks = first[0] == SOCKS;
        let (host, port) = match first[0] {
            SOCKS => read_socks(&mut client)?,
            b'C' => {
                // `CONNECT api.stripe.com:443`
                let mut lines = BufReader::new(&client);
                let first = line(&mut lines)?;
                while !line(&mut lines)?.is_empty() {}
                let place = first.split(' ').nth(1).unwrap_or_default();
                let (host, port) = place.rsplit_once(':').unwrap_or_default();
                (host.into(), port.parse().map_err(io::Error::other)?)
            }
            _ => return self.answer("http", client),
        };
        let is_ours = [&WEB_PORTS[..], &MAIL_PORTS, &ENCRYPTED_MAIL_PORTS]
            .iter()
            .any(|ports| ports.contains(&port));
        // Without an answer, the app sees that the connection failed.
        let server = match is_ours {
            true => None,
            false => Some(TcpStream::connect((host, port))?),
        };
        client.write_all(match is_socks {
            true => &[SOCKS, 0, 0, 1, 0, 0, 0, 0, 0, 0],
            false => b"HTTP/1.1 200 \r\n\r\n",
        })?;
        match server {
            Some(server) => tunnel(client, server),
            None if WEB_PORTS.contains(&port) => self.connect(client),
            None if MAIL_PORTS.contains(&port) => self.receive_mail(client, LOGIN),
            None => self.receive_encrypted_mail(client, LOGIN, true),
        }
    }

    fn connect(&self, client: TcpStream) -> io::Result<()> {
        const TLS_HANDSHAKE: u8 = 22;
        client.set_nodelay(true)?;
        let mut first = [0];
        client.peek(&mut first)?;
        if first[0] != TLS_HANDSHAKE {
            return self.answer("http", client);
        }
        let name = server_name(&client)?;
        if has_host(&self.let_through, &name) {
            // As it is, since it could be something else than HTTP/1.1 in there.
            return tunnel(client, TcpStream::connect((name, 443))?);
        }
        self.answer("https", self.encrypt(client)?)
    }

    fn encrypt(&self, client: TcpStream) -> io::Result<StreamOwned<ServerConnection, TcpStream>> {
        let connection = ServerConnection::new(Arc::clone(&self.encryption));
        Ok(StreamOwned::new(
            connection.map_err(io::Error::other)?,
            client,
        ))
    }

    fn receive_mail(&self, client: TcpStream, offers: &[&str]) -> io::Result<()> {
        client.set_nodelay(true)?;
        let with_encryption = [offers, &["STARTTLS"]].concat();
        match mail::receive(&client, &with_encryption, true, &self.log)? {
            End::Encrypt => self.receive_encrypted_mail(client, offers, false),
            End::Closed => Ok(()),
        }
    }

    fn receive_encrypted_mail(
        &self,
        client: TcpStream,
        offers: &[&str],
        greets: bool,
    ) -> io::Result<()> {
        client.set_nodelay(true)?;
        mail::receive(self.encrypt(client)?, offers, greets, &self.log).map(drop)
    }

    /// Answers the calls of one connection.
    fn answer(&self, scheme: &str, client: impl Read + Write) -> io::Result<()> {
        let mut client = BufReader::new(client);
        while let Some(call) = Call::read(&mut client)? {
            let host = call.header("host").to_string();
            let url = format!("{scheme}://{host}");
            let name = host.split(':').next().unwrap_or_default();
            let is_passed =
                READS.contains(&call.method.as_str()) || has_host(&self.let_through, name);
            let is_saved = !is_passed && has_host(&self.save_answers, name);
            let is_held = !is_passed && !is_saved;
            let moment = self.log.sent();
            self.log.add([Transaction {
                moment,
                statements: vec![call.statement(&url, is_held)],
            }]);
            let reply = match is_held {
                true => call.empty_reply(),
                false if is_saved => self.saved_reply(&call, &url)?,
                false => self.pass_on(&call, &url),
            };
            self.log.answered();
            client.get_mut().write_all(&reply)?;
            client.get_mut().flush()?;
        }
        Ok(())
    }

    /// Asks the service only if no version has sent the same before.
    fn saved_reply(&self, call: &Call, url: &str) -> io::Result<Vec<u8>> {
        // The versions run at the same time, and the others have to wait for the first one's answer.
        static ASKING: Mutex<()> = Mutex::new(());
        let _asking = ASKING.lock().unwrap();
        let sent = call.statement(url, false);
        let mut name = DefaultHasher::new();
        // The time or an id in the text would make it another one in every run.
        (sent.sql, values::masked(&sent.parameters[0])).hash(&mut name);
        let file = self.answers.join(format!("{:x}", name.finish()));
        if let Ok(reply) = fs::read(&file) {
            return Ok(reply);
        }
        let reply = self.pass_on(call, url);
        // An error can be gone the next time.
        if reply.starts_with(b"HTTP/1.1 2") {
            fs::create_dir_all(&self.answers)?;
            let unfinished = file.with_extension("part");
            fs::write(&unfinished, &reply)?;
            fs::rename(unfinished, file)?;
        }
        Ok(reply)
    }

    fn pass_on(&self, call: &Call, url: &str) -> Vec<u8> {
        let Call {
            method,
            path,
            headers,
            body,
        } = call;
        match record::forward(&self.agent, url, method, path, headers, body) {
            Ok((parts, body)) => {
                let text = |value: &[u8]| String::from_utf8_lossy(value).into_owned();
                let mut headers: Vec<_> = record::headers_to_pass(&parts.headers)
                    .map(|(name, value)| (name.to_string(), text(value)))
                    .collect();
                // Without a body only the service knows how long it would be.
                if method == "HEAD"
                    && let Some(length) = parts.headers.get("content-length")
                {
                    headers.push(("content-length".into(), text(length.as_bytes())));
                }
                let length = (method != "HEAD").then_some(body.len());
                reply(parts.status.as_u16(), headers, length, &body)
            }
            Err(error) => {
                let body = format!("backend-checker: {error:#}");
                reply(502, Vec::new(), Some(body.len()), body.as_bytes())
            }
        }
    }
}

/// The host of an AI service in a call such as `POST https://api.openai.com/v1/responses`.
pub fn ai_service(call: &str) -> Option<&str> {
    let host = call.split("://").nth(1)?.split(['/', ' ']).next()?;
    let names = AI_SERVICES.map(String::from);
    has_host(&names, host).then_some(host)
}

/// Whether the host or a domain it belongs to is one of these.
fn has_host(names: &[String], host: &str) -> bool {
    names.iter().any(|name| {
        let before = host.strip_suffix(name.as_str());
        before.is_some_and(|before| before.is_empty() || before.ends_with('.'))
    })
}

/// Where a SOCKS 5 client wants to go: https://www.rfc-editor.org/rfc/rfc1928
fn read_socks(client: &mut TcpStream) -> io::Result<(String, u16)> {
    let read = |mut client: &TcpStream, length: u8| {
        let mut bytes = vec![0; length.into()];
        client.read_exact(&mut bytes).map(|()| bytes)
    };
    let logins = read(client, 2)?[1];
    read(client, logins)?;
    // Without a login.
    client.write_all(&[5, 0])?;
    let host = match read(client, 4)?[3] {
        1 => {
            let address = read(client, 4)?;
            Ipv4Addr::from_octets(address.try_into().unwrap()).to_string()
        }
        4 => {
            let address = read(client, 16)?;
            Ipv6Addr::from_octets(address.try_into().unwrap()).to_string()
        }
        _ => {
            let length = read(client, 1)?[0];
            String::from_utf8_lossy(&read(client, length)?).into()
        }
    };
    let port = read(client, 2)?;
    Ok((host, u16::from_be_bytes([port[0], port[1]])))
}

/// The name in the first message of an encrypted connection, which stays unread.
fn server_name(client: &TcpStream) -> io::Result<String> {
    let mut message = vec![0; 16 * 1024];
    loop {
        let length = client.peek(&mut message)?;
        let mut acceptor = Acceptor::default();
        let mut rest = &message[..length];
        while !rest.is_empty() {
            acceptor.read_tls(&mut rest)?;
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => {
                let hello = accepted.client_hello();
                return Ok(hello.server_name().unwrap_or_default().into());
            }
            // The rest of it is still on its way.
            Ok(None) if length < message.len() => sleep(Duration::from_millis(1)),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

fn tunnel(client: TcpStream, server: TcpStream) -> io::Result<()> {
    let (mut from_client, mut to_server) = (client.try_clone()?, server.try_clone()?);
    let (mut from_server, mut to_client) = (server, client);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = io::copy(&mut from_client, &mut to_server);
            let _ = to_server.shutdown(std::net::Shutdown::Write);
        });
        let copied = io::copy(&mut from_server, &mut to_client);
        let _ = to_client.shutdown(std::net::Shutdown::Both);
        copied.map(|_| ())
    })
}

impl Call {
    /// The next one, or `None` if the app has closed the connection.
    fn read(client: &mut BufReader<impl Read + Write>) -> io::Result<Option<Self>> {
        let first = line(client)?;
        let mut words = first.split(' ');
        let (Some(method), Some(path)) = (words.next(), words.next()) else {
            return Ok(None);
        };
        // With the host in front if the app has a proxy. It's in a header too.
        let path = match path.strip_prefix("http://") {
            Some(rest) => &rest[rest.find('/').unwrap_or(rest.len())..],
            None => path,
        };
        let mut call = Self {
            method: method.into(),
            path: path.into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        loop {
            let line = line(client)?;
            let Some((name, value)) = line.split_once(':') else {
                break;
            };
            call.headers
                .push((name.to_lowercase(), value.trim().to_string()));
        }
        if call.header("expect") == "100-continue" {
            client
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            client.get_mut().flush()?;
        }
        if call.header("transfer-encoding").contains("chunked") {
            loop {
                let size = line(client)?;
                let size = size.split(';').next().unwrap_or_default();
                let size = u64::from_str_radix(size, 16).map_err(io::Error::other)?;
                client.take(size).read_to_end(&mut call.body)?;
                if size == 0 {
                    // There can be more headers after the last one.
                    while !line(client)?.is_empty() {}
                    break;
                }
                line(client)?;
            }
        } else if let Ok(length) = call.header("content-length").parse() {
            client.take(length).read_to_end(&mut call.body)?;
        }
        Ok(Some(call))
    }

    fn header(&self, name: &str) -> &str {
        let mut headers = self.headers.iter();
        let found = headers.find(|(other, _)| other == name);
        found.map(|(_, value)| value.as_str()).unwrap_or_default()
    }

    /// Ids are left out of the name, so calls that only differ in those go together.
    fn statement(&self, url: &str, is_held: bool) -> Statement {
        let path = self.path.split('?').next().unwrap_or_default();
        let parts = path.split('/').map(|part| {
            let is_number = part.bytes().all(|byte| byte.is_ascii_digit());
            match is_number && !part.is_empty() {
                true => "*".into(),
                false => values::masked(part),
            }
        });
        let name = parts.collect::<Vec<_>>().join("/");
        let mut sent = match self.content() {
            Value::Object(fields) => fields,
            Value::Null => Map::new(),
            other => Map::from_iter([("body".into(), other)]),
        };
        if name != self.path {
            sent.insert("url".into(), self.path.clone().into());
        }
        Statement {
            sql: format!("{} {url}{name}", self.method),
            parameters: vec![Value::Object(sent).to_string()],
            kind: if is_held { Kind::Held } else { Kind::Passed },
        }
    }

    fn content(&self) -> Value {
        if self.body.is_empty() {
            return Value::Null;
        }
        let Ok(text) = std::str::from_utf8(&self.body) else {
            return json!(format!("{} bytes", self.body.len()));
        };
        let kind = self.header("content-type");
        if kind.starts_with("application/x-www-form-urlencoded") {
            let fields = recording::form_fields(text).into_iter();
            return Value::Object(fields.map(|(name, value)| (name, value.into())).collect());
        }
        if let Some((_, boundary)) = kind.split_once("boundary=") {
            // It's another one every time.
            return text.replace(boundary.trim_matches('"'), "*").into();
        }
        serde_json::from_str(text).unwrap_or_else(|_| text.into())
    }

    /// An empty object if the service speaks JSON. Most apps can go on with that, and none of them
    /// takes it for an error and tries again.
    fn empty_reply(&self) -> Vec<u8> {
        let kinds = [self.header("accept"), self.header("content-type")];
        let is_json = kinds
            .iter()
            .any(|kind| kind.contains("json") || kind.contains("form"));
        let (headers, body) = match is_json {
            true => {
                let kind = ("content-type".into(), "application/json".into());
                (vec![kind], "{}")
            }
            false => (Vec::new(), ""),
        };
        reply(200, headers, Some(body.len()), body.as_bytes())
    }
}

/// As it's sent. Without a `length` for HEAD, where `headers` can have the one of the service.
fn reply(
    status: u16,
    headers: Vec<(String, String)>,
    length: Option<usize>,
    body: &[u8],
) -> Vec<u8> {
    let mut text = format!("HTTP/1.1 {status} \r\n");
    for (name, value) in headers {
        text += &format!("{name}: {value}\r\n");
    }
    if let Some(length) = length {
        text += &format!("content-length: {length}\r\n");
    }
    [(text + "\r\n").as_bytes(), body].concat()
}

/// Without its end. Empty if there's nothing more to read.
fn line(from: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    from.read_until(b'\n', &mut line)?;
    Ok(String::from_utf8_lossy(line.trim_ascii_end()).into())
}

/// Writes a file in Java's own format, JKS, with `certificate` and the ones everybody trusts. It ends
/// without a checksum, which Java only looks at if there's a password.
fn trust_store(certificate: &[u8]) -> Vec<u8> {
    let usual = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter();
    let certificates: Vec<_> = usual.map(|usual| &usual[..]).chain([certificate]).collect();
    let mut file = vec![0xfe, 0xed, 0xfe, 0xed, 0, 0, 0, 2];
    file.extend((certificates.len() as u32).to_be_bytes());
    let text = |file: &mut Vec<u8>, text: &str| {
        file.extend((text.len() as u16).to_be_bytes());
        file.extend(text.as_bytes());
    };
    for (index, certificate) in certificates.into_iter().enumerate() {
        const IS_TRUSTED: u32 = 2;
        file.extend(IS_TRUSTED.to_be_bytes());
        text(&mut file, &index.to_string());
        // When it was added.
        file.extend([0; 8]);
        text(&mut file, "X.509");
        file.extend((certificate.len() as u32).to_be_bytes());
        file.extend(certificate);
    }
    file
}

/// Makes a certificate for every service an app connects to.
#[derive(Debug)]
struct Issuer(CertifiedIssuer<'static, KeyPair>);

impl Issuer {
    fn new() -> Result<Self> {
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "backend-checker");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let issuer = CertifiedIssuer::self_signed(params, KeyPair::generate()?)?;
        Ok(Self(issuer))
    }

    fn certificate(&self, names: Vec<String>) -> Result<CertifiedKey> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(names)?;
        params.use_authority_key_identifier_extension = true;
        let certificate = params.signed_by(&key, &self.0)?;
        let key = PrivateKeyDer::try_from(key.serialize_der()).map_err(anyhow::Error::msg)?;
        let key = aws_lc_rs::sign::any_supported_type(&key)?;
        Ok(CertifiedKey::new(vec![certificate.der().clone()], key))
    }
}

impl ResolvesServerCert for Issuer {
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        // Apps only say a name, and nothing if they connect to an address.
        let names = match hello.server_name() {
            Some(name) => vec![name.into()],
            None => vec!["127.0.0.1".into(), "::1".into()],
        };
        self.certificate(names).ok().map(Arc::new)
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::path::Path;

    use super::*;

    /// An app that sends its calls to the check.
    fn app(settings: &str, answers: &Path) -> (Outside, BufReader<TcpStream>) {
        let settings = toml::from_str(&format!("start = ''\n{settings}")).unwrap();
        let outside = Outside::start(&settings, answers.into(), &Log::default()).unwrap();
        let app = TcpStream::connect(("127.0.0.1", outside.elsewhere[&80])).unwrap();
        (outside, BufReader::new(app))
    }

    #[test]
    fn passes_on_the_length_that_was_asked_for() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = service.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut call = BufReader::new(service.accept().unwrap().0);
            while !line(&mut call).unwrap().is_empty() {}
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 1234\r\n\r\n";
            call.get_mut().write_all(answer).unwrap();
        });
        let (_outside, mut app) = app("", Path::new(""));
        let call = format!("HEAD /file HTTP/1.1\r\nhost: {host}\r\n\r\n");
        app.get_mut().write_all(call.as_bytes()).unwrap();
        let lines = std::iter::from_fn(|| line(&mut app).ok().filter(|line| !line.is_empty()));
        assert!(lines.skip(1).eq(["content-length: 1234"]));
    }

    #[test]
    fn asks_once_for_an_answer_to_save() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = service.local_addr().unwrap();
        std::thread::spawn(move || {
            for (count, status) in [500, 200, 200].into_iter().enumerate() {
                let mut call = BufReader::new(service.accept().unwrap().0);
                Call::read(&mut call).unwrap();
                let answer = format!("HTTP/1.1 {status} OK\r\ncontent-length: 1\r\n\r\n{count}");
                call.get_mut().write_all(answer.as_bytes()).unwrap();
            }
        });
        let folder = std::env::temp_dir().join(format!("answers-{}", std::process::id()));
        let (outside, mut app) = app("save_answers = ['127.0.0.1']", &folder);
        let mut ask = |text: &str| {
            let length = text.len();
            let call = format!(
                "POST /ask HTTP/1.1\r\nhost: {host}\r\ncontent-length: {length}\r\n\r\n{text}"
            );
            app.get_mut().write_all(call.as_bytes()).unwrap();
            while !line(&mut app).unwrap().is_empty() {}
            let mut answer = [0];
            app.read_exact(&mut answer).unwrap();
            char::from(answer[0])
        };
        // An error isn't kept, and the time doesn't make it another question.
        assert_eq!(ask("Hello, it's 2026-12-27T10:00:00Z"), '0');
        assert_eq!(ask("Hello, it's 2026-12-27T10:00:00Z"), '1');
        assert_eq!(ask("Hello, it's 2026-12-27T10:00:05Z"), '1');
        assert_eq!(ask("Bye, it's 2026-12-27T10:00:05Z"), '2');
        drop(outside);
        fs::remove_dir_all(folder).unwrap();
    }
}
