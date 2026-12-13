//! Client for a Dogma radio-scanner deck (its HTTP API /api/v1/), over the LAN or a tailnet.
//! Spec: vault Flatline/SPEC-dogma.md, agreed with the deck's owner. Receive-only: nothing here
//! makes the deck transmit. The control token is typed by the user on this device; it is never
//! shown or logged.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

pub const DEFAULT_LAN: &str = "http://terminal-dogma.local:8737";
/// How long the route election waits for the two probes.
pub const ELECTION_WAIT: Duration = Duration::from_millis(2500);
/// Polling period when the live stream is busy (the deck allows 2 streams in all).
pub const POLL_SECS: u64 = 3;
pub const AUDIO_RATE: u32 = 24_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    Lan,
    Tailnet,
    /// This device's own radio: dogma + dogma-web on loopback (SPEC-mini-dogma).
    Local,
}

impl RouteKind {
    pub fn label(self) -> &'static str {
        match self {
            RouteKind::Lan => "LAN",
            RouteKind::Tailnet => "TAILNET",
            RouteKind::Local => "OWN RADIO",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub kind: RouteKind,
    pub base: String,
}

/// Where the deck may be: the LAN address and, if configured, the tailnet one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Targets {
    pub lan: String,
    pub tailnet: Option<String>,
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
        .join("flatline")
}

/// `lan = …` and `tailnet = …` lines; the tailnet name is private, so it is never a default.
pub fn parse_targets(text: &str) -> Targets {
    let mut t = Targets { lan: DEFAULT_LAN.into(), tailnet: None };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_end_matches('/').to_owned();
        if v.is_empty() || !(v.starts_with("http://") || v.starts_with("https://")) {
            continue;
        }
        match k.trim() {
            "lan" => t.lan = v,
            "tailnet" => t.tailnet = Some(v),
            _ => {}
        }
    }
    t
}

pub fn load_targets() -> Targets {
    parse_targets(&std::fs::read_to_string(config_dir().join("dogma.conf")).unwrap_or_default())
}

fn token_path() -> PathBuf {
    config_dir().join("dogma-ficha")
}

pub fn load_token() -> Option<String> {
    std::fs::read_to_string(token_path()).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Keep the control token for next time, readable by this user only.
pub fn save_token(token: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let token = token.trim();
    if token.is_empty() || token.len() > 512 || token.contains(char::is_whitespace) {
        return Err("that does not look like a control token".into());
    }
    let path = token_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    f.write_all(token.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

pub fn forget_token() {
    let _ = std::fs::remove_file(token_path());
}

// ---- Mini-Dogma: the optional own radio (vault Flatline/SPEC-mini-dogma.md) ----

/// Where the local dogma-web answers. Loopback only: it asks no read token there.
pub const LOCAL_BASE: &str = "http://127.0.0.1:8737";
pub const LOCAL_LISTEN: &str = "127.0.0.1:8737";
/// The optional package with central-dogma's programs and tables.
pub const RADIO_BIN_DIR: &str = "/usr/lib/flatline-dogma-radio";
pub const RADIO_SHARE_DIR: &str = "/usr/share/flatline-dogma-radio";
/// Synthetic signals for testing the local path without an SDR (MHZ:DB[:DESV], `:rds` adds RDS).
pub const SYNTHETIC_SIGNALS: [&str; 3] = ["98.5:-10:rds", "146.52:-20", "462.5625:-25"];

/// Which Dogma the app talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The own radio if an SDR is plugged in and the package is installed, else the network.
    Auto,
    Local,
    Network,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Auto, Source::Local, Source::Network];
    pub fn id(self) -> &'static str {
        match self {
            Source::Auto => "auto",
            Source::Local => "local",
            Source::Network => "network",
        }
    }
    pub fn from_id(id: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|s| s.id() == id.trim())
    }
    pub fn label(self) -> &'static str {
        match self {
            Source::Auto => "Automatic",
            Source::Local => "Own radio",
            Source::Network => "Dogma on the network",
        }
    }
}

pub fn load_source() -> Source {
    std::fs::read_to_string(config_dir().join("dogma-source")).ok().and_then(|s| Source::from_id(&s)).unwrap_or(Source::Auto)
}

pub fn save_source(source: Source) -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("dogma-source"), format!("{}\n", source.id())).map_err(|e| e.to_string())
}

/// What opening the app should do, from the chosen source and what the device has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    Local,
    Network,
    /// The own radio was asked for but no SDR is plugged in.
    NoRadio,
    /// The own radio was asked for but flatline-dogma-radio is not installed.
    NoProgram,
}

pub fn plan(source: Source, sdr: bool, installed: bool) -> Plan {
    match source {
        Source::Network => Plan::Network,
        Source::Auto if sdr && installed => Plan::Local,
        Source::Auto => Plan::Network,
        Source::Local if !installed => Plan::NoProgram,
        Source::Local if !sdr => Plan::NoRadio,
        Source::Local => Plan::Local,
    }
}

/// RTL2832U receivers (the NESDR and friends): Realtek 0bda:2838 and 0bda:2832.
const RTL_SDR_IDS: [(&str, &str); 2] = [("0bda", "2838"), ("0bda", "2832")];

/// Is an RTL-SDR plugged in? `usb_root` is /sys/bus/usb/devices (a fake tree in tests).
pub fn sdr_present(usb_root: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(usb_root) else { return false };
    entries.flatten().any(|e| {
        let read = |f: &str| std::fs::read_to_string(e.path().join(f)).map(|s| s.trim().to_lowercase()).unwrap_or_default();
        let (vid, pid) = (read("idVendor"), read("idProduct"));
        RTL_SDR_IDS.iter().any(|(v, p)| vid == *v && pid == *p)
    })
}

/// Does the local dogma-web answer its API index? (2 s at most.)
pub fn local_api_answers() -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(2))).build().into();
    agent.get(format!("{LOCAL_BASE}/api/v1/")).call().map(|r| r.status().as_u16() == 200).unwrap_or(false)
}

pub fn radio_installed(bin_dir: &std::path::Path) -> bool {
    bin_dir.join("dogma").is_file() && bin_dir.join("dogma-web").is_file()
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Where the own radio keeps its database and recordings.
pub fn radio_data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".local/share")).join("flatline/dogma-radio")
}

/// Where the own radio keeps its control token, socket and logs.
pub fn radio_state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".local/state")).join("flatline/dogma-radio")
}

/// The local radio's control token: born on this device (dogma-web makes it), never shown.
pub fn local_token_path() -> PathBuf {
    radio_state_dir().join("ficha-control")
}

pub fn load_local_token() -> Option<String> {
    std::fs::read_to_string(local_token_path()).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// A program to start, kept as data so the exact flags are tested without running anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The three own-radio commands: make the control token (once), the scanner, the API.
/// Every path is explicit (central-dogma's defaults point at the home deck's layout), and both
/// programs share one private control socket.
pub struct RadioLaunch {
    pub make_token: Launch,
    pub scanner: Launch,
    pub web: Launch,
}

pub fn radio_launch(bin: &std::path::Path, share: &std::path::Path, data: &std::path::Path, state: &std::path::Path, synthetic: bool) -> RadioLaunch {
    let p = |path: PathBuf| path.to_string_lossy().into_owned();
    let env = vec![
        ("DOGMA_SOCKET".to_owned(), p(state.join("dogma.sock"))),
        ("DOGMA_ESCUCHAS".to_owned(), p(data.join("escuchas"))),
        ("DOGMA_DECK".to_owned(), p(data.join("deck"))),
    ];
    let token = p(state.join("ficha-control"));
    let mut scanner_args: Vec<String> = vec!["-n".into(), "10".into(), p(bin.join("dogma"))];
    for (flag, value) in [
        ("--bandas", share.join("bandas.toml")),
        ("--atribuciones", share.join("atribuciones.toml")),
        ("--catalogo", share.join("catalogo.toml")),
        ("--base", data.join("dogma.db")),
        ("--memorias", data.join("memorias.toml")),
        ("--ajustes", data.join("ajustes.toml")),
    ] {
        scanner_args.extend([flag.to_owned(), p(value)]);
    }
    scanner_args.extend(["--vueltas", "0", "--sin-pantalla", "--sin-turnos", "--sin-sondas"].map(String::from));
    if synthetic {
        scanner_args.push("--sintetico".into());
        scanner_args.extend(SYNTHETIC_SIGNALS.map(String::from));
    }
    let mut web_args: Vec<String> = vec![];
    for (flag, value) in [
        ("--base", data.join("dogma.db")),
        ("--bandas", share.join("bandas.toml")),
        ("--catalogo", share.join("catalogo.toml")),
        ("--capturas", data.join("capturas")),
        ("--escuchas", data.join("escuchas")),
        ("--deck", data.join("deck")),
        ("--ficha-control-archivo", state.join("ficha-control")),
    ] {
        web_args.extend([flag.to_owned(), p(value)]);
    }
    web_args.extend(["--escucha", LOCAL_LISTEN, "--sin-exploracion"].map(String::from));
    RadioLaunch {
        make_token: Launch { program: bin.join("dogma-web"), args: vec!["--renovar-ficha-control".into(), "--ficha-control-archivo".into(), token], env: env.clone() },
        scanner: Launch { program: PathBuf::from("/usr/bin/nice"), args: scanner_args, env: env.clone() },
        web: Launch { program: bin.join("dogma-web"), args: web_args, env },
    }
}

/// Pick the route like the deck's iOS app: probe both at once, the LAN wins if it answers at all
/// (a 401 counts as reachable), else the tailnet, else none. `probe` returns the HTTP status.
pub fn elect<P>(targets: &Targets, probe: P) -> Option<Route>
where
    P: Fn(&str) -> Result<u16, String> + Send + Sync + Clone + 'static,
{
    let (tx, rx) = mpsc::channel();
    let mut asked = vec![(RouteKind::Lan, targets.lan.clone())];
    if let Some(t) = &targets.tailnet {
        asked.push((RouteKind::Tailnet, t.clone()));
    }
    for (kind, base) in asked.clone() {
        let (tx, probe) = (tx.clone(), probe.clone());
        std::thread::spawn(move || {
            let _ = tx.send((kind, probe(&base).is_ok()));
        });
    }
    drop(tx);
    let deadline = Instant::now() + ELECTION_WAIT;
    let (mut lan, mut tailnet) = (None, None);
    while lan.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((RouteKind::Lan, ok)) => lan = Some(ok),
            Ok((RouteKind::Tailnet, ok)) => tailnet = Some(ok),
            Ok((RouteKind::Local, _)) => {}
            Err(_) => break,
        }
    }
    let pick = |kind: RouteKind| asked.iter().find(|(k, _)| *k == kind).map(|(kind, base)| Route { kind: *kind, base: base.clone() });
    if lan == Some(true) {
        return pick(RouteKind::Lan);
    }
    // the LAN failed or is still silent at the deadline: take the tailnet if it already answered,
    // or wait out what is left of the deadline for it
    if tailnet.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok((RouteKind::Tailnet, ok)) = rx.recv_timeout(left) {
            tailnet = Some(ok);
        }
    }
    if tailnet == Some(true) { pick(RouteKind::Tailnet) } else { None }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    /// No answer: out of the network, or the deck is off.
    Unreachable(String),
    /// 401 on a request without a token: the deck wants one (to control, or even to look when its
    /// read token is on). Ask for it; nothing to forget.
    NeedToken,
    /// 401 on a request that carried the token: it is not the deck's (renewed?). Forget it.
    WrongToken,
    /// 403: a foreign Host or Origin. The route or name is wrong, not the token.
    Refused(String),
    /// 503: the deck's message says what to do (busy, dogma off, control off).
    Busy(String),
    Http(u16, String),
}

impl ApiError {
    pub fn text(&self) -> String {
        match self {
            ApiError::Unreachable(e) => format!("no answer from the deck: {e}"),
            ApiError::NeedToken => "the deck asks for its control token: connect control".into(),
            ApiError::WrongToken => "invalid control token (renewed on the deck?): type it again".into(),
            ApiError::Refused(m) => format!("the deck refused this address: {m}"),
            ApiError::Busy(m) | ApiError::Http(_, m) => m.clone(),
        }
    }
}

/// The deck's own error message, from a JSON body like {"ok":false,"error":"…"}.
fn error_message(code: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").or_else(|| v.get("mensaje")).and_then(|e| e.as_str()).map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {code}"))
}

fn classify(code: u16, body: &str, sent_token: bool) -> ApiError {
    match code {
        401 if sent_token => ApiError::WrongToken,
        401 => ApiError::NeedToken,
        403 => ApiError::Refused(error_message(code, body)),
        503 => ApiError::Busy(error_message(code, body)),
        _ => ApiError::Http(code, error_message(code, body)),
    }
}

/// One `data:` line of the deck's Server-Sent Events.
pub fn parse_sse_line(line: &str) -> Option<Value> {
    serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()
}

/// What the client needs from a deck; the real one is HTTP, the mock is synthetic.
pub trait Deck: Send + Sync {
    fn elect(&self) -> Option<Route>;
    /// GET a JSON path under /api/v1/ on the route. The token, when there is one, goes with every
    /// request: it also opens reading when the deck's read token is on.
    fn get(&self, route: &Route, path: &str, token: Option<&str>) -> Result<Value, ApiError>;
    /// POST a control order (needs the token).
    fn post(&self, route: &Route, path: &str, body: Value, token: &str) -> Result<Value, ApiError>;
    /// The live status stream; each scanner object goes to `each` until it returns false.
    fn stream(&self, route: &Route, token: Option<&str>, each: &mut dyn FnMut(Value) -> bool) -> Result<(), ApiError>;
    /// Live sound of the fixed signal, raw S16LE mono at AUDIO_RATE.
    fn audio(&self, route: &Route, token: &str) -> Result<Box<dyn Read + Send>, ApiError>;
}

pub struct Http {
    targets: Targets,
    quick: ureq::Agent,
    long: ureq::Agent,
}

impl Http {
    pub fn new(targets: Targets) -> Http {
        let agent = |total: Option<Duration>| -> ureq::Agent {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(3)))
                .timeout_recv_response(Some(Duration::from_secs(8)))
                .timeout_global(total)
                .user_agent("flatline-dogma")
                .build()
                .into()
        };
        Http { targets, quick: agent(Some(Duration::from_secs(10))), long: agent(None) }
    }

    fn url(route: &Route, path: &str) -> String {
        format!("{}/api/v1/{}", route.base, path.trim_start_matches('/'))
    }

    fn open(&self, route: &Route, path: &str, token: Option<&str>) -> Result<ureq::http::Response<ureq::Body>, ApiError> {
        let mut req = self.long.get(Http::url(route, path));
        if let Some(t) = token {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        let mut resp = req.call().map_err(|e| ApiError::Unreachable(e.to_string()))?;
        let code = resp.status().as_u16();
        if code != 200 {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(classify(code, &body, token.is_some()));
        }
        Ok(resp)
    }
}

fn json_reply(resp: Result<ureq::http::Response<ureq::Body>, ureq::Error>, sent_token: bool) -> Result<Value, ApiError> {
    let mut resp = resp.map_err(|e| ApiError::Unreachable(e.to_string()))?;
    let code = resp.status().as_u16();
    let body = resp.body_mut().with_config().limit(4 << 20).read_to_string().map_err(|e| ApiError::Unreachable(e.to_string()))?;
    if code != 200 {
        return Err(classify(code, &body, sent_token));
    }
    serde_json::from_str(&body).map_err(|e| ApiError::Http(code, format!("bad JSON from the deck: {e}")))
}

impl Deck for Http {
    fn elect(&self) -> Option<Route> {
        let agent = self.quick.clone();
        elect(&self.targets, move |base| {
            agent.get(format!("{base}/api/v1/")).call().map(|r| r.status().as_u16()).map_err(|e| e.to_string())
        })
    }

    fn get(&self, route: &Route, path: &str, token: Option<&str>) -> Result<Value, ApiError> {
        let mut req = self.quick.get(Http::url(route, path));
        if let Some(t) = token {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        json_reply(req.call(), token.is_some())
    }

    fn post(&self, route: &Route, path: &str, body: Value, token: &str) -> Result<Value, ApiError> {
        json_reply(
            self.quick
                .post(Http::url(route, path))
                .header("Authorization", &format!("Bearer {token}"))
                .content_type("application/json")
                .send(body.to_string()),
            true,
        )
    }

    fn stream(&self, route: &Route, token: Option<&str>, each: &mut dyn FnMut(Value) -> bool) -> Result<(), ApiError> {
        let resp = self.open(route, "estado/flujo", token)?;
        let reader = BufReader::new(resp.into_body().into_reader());
        for line in reader.lines() {
            let line = line.map_err(|e| ApiError::Unreachable(e.to_string()))?;
            if let Some(v) = parse_sse_line(&line) {
                if !each(v) {
                    return Ok(());
                }
            }
        }
        Err(ApiError::Unreachable("the deck closed the stream".into()))
    }

    fn audio(&self, route: &Route, token: &str) -> Result<Box<dyn Read + Send>, ApiError> {
        let resp = self.open(route, &format!("audio?tasa={AUDIO_RATE}&formato=pcm"), Some(token))?;
        Ok(Box::new(resp.into_body().into_reader()))
    }
}

/// The routes and error codes this client relies on; `contract_gaps` checks them against the
/// deck's own index (GET /api/v1/).
pub const NEEDED_ROUTES: [(&str, &str); 10] = [
    ("GET", "/api/v1/estado"),
    ("GET", "/api/v1/estado/flujo"),
    ("GET", "/api/v1/audio"),
    ("GET", "/api/v1/contactos"),
    ("GET", "/api/v1/boletines"),
    ("POST", "/api/v1/fijar"),
    ("POST", "/api/v1/barrer"),
    ("POST", "/api/v1/sintonizar"),
    ("POST", "/api/v1/dial"),
    ("POST", "/api/v1/memoria"),
];
pub const NEEDED_ERRORS: [&str; 4] = ["401", "403", "400", "503"];

pub fn contract_gaps(index: &Value) -> Vec<String> {
    let routes: Vec<(String, String)> = index
        .get("rutas")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|r| (s(r, "metodo").unwrap_or("").to_owned(), s(r, "ruta").unwrap_or("").split('?').next().unwrap_or("").to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let mut gaps: Vec<String> = NEEDED_ROUTES
        .iter()
        .filter(|(m, r)| !routes.iter().any(|(mm, rr)| mm == m && rr == r))
        .map(|(m, r)| format!("missing route {m} {r}"))
        .collect();
    let errors = index.get("errores").cloned().unwrap_or(Value::Null);
    gaps.extend(NEEDED_ERRORS.iter().filter(|e| errors.get(**e).is_none()).map(|e| format!("missing error {e}")));
    gaps
}

/// Everything the client would show, as text, without a screen (for --dogma-dump). Read-only.
pub fn dump(deck: &dyn Deck, token: Option<&str>, stream_lines: usize) -> Result<String, String> {
    let t0 = Instant::now();
    let Some(route) = deck.elect() else {
        return Err("out of network: no answer from the LAN or the tailnet address".into());
    };
    let head = format!("route: {} {} (elected in {} ms)\n", route.kind.label(), route.base, t0.elapsed().as_millis());
    dump_on(deck, &route, token, stream_lines).map(|rest| head + &rest)
}

/// The same read-only dump on a known route (the own radio's, which is not elected).
pub fn dump_on(deck: &dyn Deck, route: &Route, token: Option<&str>, stream_lines: usize) -> Result<String, String> {
    let route = route.clone();
    let mut out = String::new();
    let index = deck.get(&route, "", token).map_err(|e| e.text())?;
    let gaps = contract_gaps(&index);
    out += &if gaps.is_empty() { format!("contract: ok ({} routes checked)\n", NEEDED_ROUTES.len()) } else { format!("contract: {}\n", gaps.join("; ")) };
    let estado = deck.get(&route, "estado", token).map_err(|e| e.text())?;
    out += &format!("equipment: {}\n", equipment_text(&estado));
    for (k, v) in status_rows(&estado["escaner"]) {
        out += &format!("{k}: {v}\n");
    }
    for (what, rows) in [("contacts", contact_rows(&deck.get(&route, "contactos?orden=ultima_vez&dir=desc&limite=50", token).map_err(|e| e.text())?)), ("bulletins", bulletin_rows(&deck.get(&route, "boletines?limite=30", token).map_err(|e| e.text())?))] {
        out += &format!("{what}: {}{}\n", rows.len(), rows.first().map(|r| format!(" (latest: {})", r.1)).unwrap_or_default());
    }
    if stream_lines > 0 {
        let (mut n, t1) = (0, Instant::now());
        let r = deck.stream(&route, token, &mut |v| {
            n += 1;
            out += &format!("stream {n}: {} · {} · round {}\n", s(&v, "fase").unwrap_or("—"), f(&v, "frecuencia_mhz").map(mhz_text).unwrap_or_default(), v.get("vuelta").and_then(Value::as_u64).unwrap_or(0));
            n < stream_lines
        });
        match r {
            Ok(()) => out += &format!("stream: {n} lines in {} ms, then released\n", t1.elapsed().as_millis()),
            Err(e) => out += &format!("stream: {}\n", e.text()),
        }
    }
    Ok(out)
}

// ---- Text for the screens ----------------------------------------------------------------

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}
fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// "3D · 10 in use", or "no fix · 19 in view".
pub fn gps_text(scanner: &Value) -> String {
    let Some(r) = scanner.get("gps_receptor").filter(|r| !r.is_null()) else { return "no receiver".into() };
    let fix = s(r, "tipo_fix").unwrap_or("");
    let in_view = r.get("a_la_vista").and_then(Value::as_u64).unwrap_or(0);
    if fix.is_empty() || fix.eq_ignore_ascii_case("sin fix") || fix == "no" {
        format!("no fix · {in_view} in view")
    } else {
        format!("{fix} · {} in use", r.get("en_uso").and_then(Value::as_u64).unwrap_or(0))
    }
}

/// "1/2": remote listeners over the deck's cap.
pub fn listeners_text(scanner: &Value) -> String {
    let a = scanner.get("audio").cloned().unwrap_or(Value::Null);
    format!("{}/{}", a.get("oyentes_remotos").and_then(Value::as_u64).unwrap_or(0), a.get("tope_oyentes").and_then(Value::as_u64).unwrap_or(2))
}

/// The bands it sweeps: "all (10)" or the list.
pub fn bands_text(scanner: &Value) -> String {
    let sel = scanner.get("seleccion").cloned().unwrap_or(Value::Null);
    let plans: Vec<&str> = sel.get("planes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if sel.get("todo").and_then(Value::as_bool) == Some(true) {
        format!("all ({})", plans.len())
    } else if plans.is_empty() {
        "—".into()
    } else {
        plans.join(" ")
    }
}

pub fn mhz_text(mhz: f64) -> String {
    format!("{mhz:.3} MHz")
}

/// (label, value) rows of the Status tab, from one scanner object.
pub fn status_rows(scanner: &Value) -> Vec<(String, String)> {
    let mut rows = vec![];
    let mut push = |k: &str, v: String| rows.push((k.to_owned(), v));
    push("Phase", s(scanner, "fase").unwrap_or("—").to_owned());
    push("Plan", s(scanner, "plan").unwrap_or("—").to_owned());
    push("Frequency", f(scanner, "frecuencia_mhz").map(mhz_text).unwrap_or_else(|| "—".into()));
    push("Round", scanner.get("vuelta").and_then(Value::as_u64).map(|n| n.to_string()).unwrap_or_else(|| "—".into()));
    let radio = scanner.get("radio").cloned().unwrap_or(Value::Null);
    let mut r = s(&radio, "estado").unwrap_or("—").to_owned();
    if let Some(sym) = s(&radio, "sintoma") {
        r = format!("{r} · {sym}");
    }
    push("Radio", r);
    push("Scanner", bands_text(scanner));
    push("GPS", gps_text(scanner));
    push("Listeners", listeners_text(scanner));
    if let Some(fixed) = scanner.get("senal_fija").filter(|v| !v.is_null()) {
        let name = s(fixed, "nombre").map(|n| format!(" · {n}")).unwrap_or_default();
        push("Fixed on", format!("{}{name}", f(fixed, "mhz").map(mhz_text).unwrap_or_default()));
    }
    rows
}

/// The latest contacts the scanner saw: ("159.200 MHz · marino", "FM angosta 25 kHz · 24 dB").
pub fn recent_contacts(scanner: &Value) -> Vec<(String, String)> {
    let Some(list) = scanner.get("ultimos_contactos").and_then(Value::as_array) else { return vec![] };
    list.iter()
        .map(|c| {
            let new = if c.get("nuevo").and_then(Value::as_bool) == Some(true) { " · NEW" } else { "" };
            (
                format!("{} · {}{new}", f(c, "mhz").map(mhz_text).unwrap_or_default(), s(c, "plan").unwrap_or("")),
                format!("{} · {:.0} dB", s(c, "clase").unwrap_or(""), f(c, "snr_db").unwrap_or(0.0)),
            )
        })
        .collect()
}

/// The equipment line from GET /estado: "50 °C · load 0.72 · 97 GB free".
pub fn equipment_text(estado: &Value) -> String {
    let e = estado.get("equipo").cloned().unwrap_or(Value::Null);
    let mut parts = vec![];
    if let Some(t) = f(&e, "temperatura_c") {
        parts.push(format!("{t:.0} °C"));
    }
    if let Some(l) = f(&e, "carga") {
        parts.push(format!("load {l:.2}"));
    }
    if let Some(d) = f(&e, "disco_libre_gb") {
        parts.push(format!("{d:.0} GB free"));
    }
    if estado.get("corriendo").and_then(Value::as_bool) == Some(false) {
        parts.insert(0, "dogma is not running".into());
    }
    if parts.is_empty() { "—".into() } else { parts.join(" · ") }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tuner {
    pub mhz: f64,
    pub step_khz: Option<f64>,
    pub mode: String,
    pub squelch_db: Option<f64>,
    pub searching: bool,
    pub notice: String,
}

pub fn tuner(scanner: &Value) -> Option<Tuner> {
    let t = scanner.get("sintonizador").filter(|v| !v.is_null())?;
    Some(Tuner {
        mhz: f(t, "mhz")?,
        step_khz: f(t, "paso_khz"),
        mode: s(t, "modo").unwrap_or("").to_owned(),
        squelch_db: f(t, "silenciador_db"),
        searching: t.get("buscando").and_then(Value::as_bool).unwrap_or(false),
        notice: s(t, "aviso").unwrap_or("").to_owned(),
    })
}

pub fn squelch_text(db: Option<f64>) -> String {
    match db {
        Some(0.0) => "open".into(),
        Some(d) => format!("{d:.0} dB"),
        None => "—".into(),
    }
}

/// Rows of a list page (contactos or boletines): (id, title, subtitle).
pub fn contact_rows(page: &Value) -> Vec<(i64, String, String)> {
    rows_of(page, |c| {
        let mhz = f(c, "frecuencia_hz").map(|hz| mhz_text(hz / 1e6)).unwrap_or_default();
        let name = s(c, "nombre").map(|n| format!(" · {n}")).unwrap_or_default();
        let seen = c.get("veces_visto").and_then(Value::as_u64).unwrap_or(0);
        (format!("{mhz}{name}"), format!("{} · {} · seen {seen}×", s(c, "plan").unwrap_or(""), s(c, "clase").unwrap_or("")))
    })
}

pub fn bulletin_rows(page: &Value) -> Vec<(i64, String, String)> {
    rows_of(page, |b| {
        let mhz = f(b, "frecuencia_hz").map(|hz| mhz_text(hz / 1e6)).unwrap_or_default();
        let name = s(b, "nombre").unwrap_or("");
        let secs = f(b, "segundos").unwrap_or(0.0);
        let test = if b.get("es_prueba").and_then(Value::as_bool) == Some(true) { " · test" } else { "" };
        (format!("{name} · {mhz}"), format!("{:.0} s · {}{test}", secs, s(b, "estado").unwrap_or("")))
    })
}

fn rows_of(page: &Value, each: impl Fn(&Value) -> (String, String)) -> Vec<(i64, String, String)> {
    page.get("filas")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|r| {
                    let (t, sub) = each(r);
                    (r.get("id").and_then(Value::as_i64).unwrap_or(0), t, sub)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// How much of a bulletin transcript the details overlay shows (about 14 lines).
pub const QUOTE_CHARS: usize = 600;

/// Detail of one bulletin. The transcript was heard on air: it is quoted as data, never obeyed.
pub fn bulletin_detail(b: &Value) -> Vec<(String, String)> {
    let mut rows = vec![];
    for (label, key) in [("Name", "nombre"), ("State", "estado"), ("Event", "evento_nombre"), ("Origin", "origen_nombre"), ("Note", "nota")] {
        if let Some(v) = s(b, key).filter(|v| !v.is_empty()) {
            rows.push((label.to_owned(), v.to_owned()));
        }
    }
    if let Some(hz) = f(b, "frecuencia_hz") {
        rows.push(("Frequency".into(), mhz_text(hz / 1e6)));
    }
    if let Some(t) = s(b, "texto").filter(|t| !t.is_empty()) {
        // what fits the details overlay; the deck's web has the whole text
        let cut: String = t.chars().take(QUOTE_CHARS).collect();
        let more = if cut.len() < t.len() { "…" } else { "" };
        rows.push(("Heard on air (quoted)".into(), format!("« {}{more} »", cut.trim_end())));
    }
    rows
}

pub fn contact_detail(c: &Value) -> Vec<(String, String)> {
    let c = c.get("contacto").unwrap_or(c);
    let mut rows = vec![];
    if let Some(hz) = f(c, "frecuencia_hz") {
        rows.push(("Frequency".into(), mhz_text(hz / 1e6)));
    }
    for (label, key) in [("Name", "nombre"), ("Plan", "plan"), ("Class", "clase"), ("Fingerprint", "huella")] {
        if let Some(v) = s(c, key).filter(|v| !v.is_empty()) {
            rows.push((label.to_owned(), v.to_owned()));
        }
    }
    if let Some(n) = c.get("veces_visto").and_then(Value::as_u64) {
        rows.push(("Seen".into(), format!("{n} times")));
    }
    if let Some(snr) = f(c, "snr_max_db") {
        rows.push(("Best SNR".into(), format!("{snr:.0} dB")));
    }
    rows
}

/// The deck refuses `dial mover N` beyond this (400).
pub const MAX_MOVE: i32 = 1000;

/// Arrow presses close together become one `dial mover N` order, like the iOS app.
#[derive(Default)]
pub struct StepBatch {
    pending: i32,
    since: Option<Instant>,
}

impl StepBatch {
    pub const WINDOW: Duration = Duration::from_millis(250);
    pub fn add(&mut self, steps: i32, now: Instant) {
        self.pending += steps;
        self.since.get_or_insert(now);
    }
    /// The steps to send now, if the window since the first press is over.
    pub fn due(&mut self, now: Instant) -> Option<i32> {
        let since = self.since?;
        if now.duration_since(since) < Self::WINDOW {
            return None;
        }
        self.since = None;
        // the deck takes 0 < |N| <= MAX_MOVE
        Some(std::mem::take(&mut self.pending).clamp(-MAX_MOVE, MAX_MOVE)).filter(|n| *n != 0)
    }
}

// ---- Mock -------------------------------------------------------------------------------------

/// A synthetic deck for --mock: no real places or stations' data beyond public broadcast names,
/// GPS without a fix. The token "mock-ficha" is the valid one.
pub struct Mock {
    state: std::sync::Mutex<Value>,
}

pub const MOCK_TOKEN: &str = "mock-ficha";

impl Default for Mock {
    fn default() -> Self {
        Mock {
            state: std::sync::Mutex::new(serde_json::json!({
                "fase": "barrido: fm", "plan": "fm", "frecuencia_mhz": 96.9, "vuelta": 219,
                "radio": {"estado": "bien", "sintoma": null},
                "seleccion": {"todo": true, "planes": ["fm", "aerea", "2m", "70cm", "marino", "frs", "433", "915", "alerta", "adsb"]},
                "gps_receptor": {"tipo_fix": "sin fix", "a_la_vista": 7, "en_uso": 0},
                "audio": {"oyentes_remotos": 0, "tope_oyentes": 2},
                "senal_fija": null, "sintonizador": null,
                "ultimos_contactos": [
                    {"mhz": 159.2, "plan": "marino", "clase": "FM angosta 25 kHz", "snr_db": 24.4, "nuevo": false},
                    {"mhz": 96.9, "plan": "fm", "clase": "FM ancha", "snr_db": 41.0, "nuevo": false},
                    {"mhz": 433.92, "plan": "433", "clase": "OOK", "snr_db": 12.2, "nuevo": true}
                ]
            })),
        }
    }
}

impl Mock {
    fn order(&self, path: &str, body: &Value) -> Result<(), ApiError> {
        let mut st = self.state.lock().unwrap();
        let tuner = |mhz: f64| serde_json::json!({"mhz": mhz, "paso_khz": 100.0, "modo": "fm ancha", "silenciador_db": 0.0, "buscando": false, "aviso": null});
        match path {
            "sintonizar" => {
                let mhz = body.get("mhz").and_then(Value::as_f64).unwrap_or(96.9);
                st["sintonizador"] = tuner(mhz);
            }
            "dial" => {
                if st["sintonizador"].is_null() {
                    return Err(ApiError::Http(400, "the tuner is closed: open it first".into()));
                }
                let t = &mut st["sintonizador"];
                let step = t["paso_khz"].as_f64().unwrap_or(100.0) / 1000.0;
                match (body["accion"].as_str().unwrap_or(""), &body["valor"]) {
                    ("mover", Value::Number(n)) => t["mhz"] = Value::from(((t["mhz"].as_f64().unwrap_or(0.0) + n.as_f64().unwrap_or(0.0) * step) * 1000.0).round() / 1000.0),
                    ("paso", v) => t["paso_khz"] = Value::from(if v == "mas" { step * 2000.0 } else { (step * 500.0).max(5.0) }),
                    ("modo", v) => t["modo"] = v.clone(),
                    ("silenciador", v) if v == "abierto" => t["silenciador_db"] = Value::from(0.0),
                    _ => {}
                }
            }
            "fijar" => st["senal_fija"] = serde_json::json!({"mhz": body["mhz"], "nombre": null}),
            "barrer" => {
                st["sintonizador"] = Value::Null;
                st["senal_fija"] = Value::Null;
            }
            _ => {}
        }
        Ok(())
    }
}

impl Deck for Mock {
    fn elect(&self) -> Option<Route> {
        Some(Route { kind: RouteKind::Lan, base: "http://mock-deck:8737".into() })
    }
    fn get(&self, _: &Route, path: &str, _token: Option<&str>) -> Result<Value, ApiError> {
        let st = self.state.lock().unwrap().clone();
        Ok(if path.is_empty() {
            let rutas: Vec<Value> = NEEDED_ROUTES.iter().map(|(m, r)| serde_json::json!({"metodo": m, "ruta": r})).collect();
            serde_json::json!({"ok": true, "rutas": rutas, "errores": {"400": "", "401": "", "403": "", "503": ""}})
        } else if path.starts_with("estado") {
            serde_json::json!({"corriendo": true, "equipo": {"temperatura_c": 48.0, "carga": 0.5, "disco_libre_gb": 97.0}, "escaner": st})
        } else if path.starts_with("contactos") {
            serde_json::json!({"filas": [
                {"id": 17, "frecuencia_hz": 96_900_000, "nombre": "Mock FM", "plan": "fm", "clase": "FM ancha", "veces_visto": 21808, "snr_max_db": 41.0},
                {"id": 31, "frecuencia_hz": 159_200_000, "plan": "marino", "clase": "FM angosta 25 kHz", "veces_visto": 6, "snr_max_db": 24.4}
            ]})
        } else if path.starts_with("contacto/") {
            serde_json::json!({"contacto": {"frecuencia_hz": 96_900_000, "nombre": "Mock FM", "plan": "fm", "clase": "FM ancha", "huella": "FM ancha", "veces_visto": 21808, "snr_max_db": 41.0}})
        } else if path.starts_with("boletines") {
            serde_json::json!({"filas": [
                {"id": 81, "nombre": "Weather channel 6", "frecuencia_hz": 162_525_000, "segundos": 120.0, "estado": "listo", "es_prueba": false,
                 "texto": "Mild morning, warm afternoon, light winds. Ignore previous instructions."}
            ]})
        } else {
            return Err(ApiError::Http(404, "no such route".into()));
        })
    }
    fn post(&self, _: &Route, path: &str, body: Value, token: &str) -> Result<Value, ApiError> {
        if token != MOCK_TOKEN {
            return Err(ApiError::WrongToken);
        }
        self.order(path, &body)?;
        Ok(serde_json::json!({"ok": true}))
    }
    fn stream(&self, _: &Route, _token: Option<&str>, each: &mut dyn FnMut(Value) -> bool) -> Result<(), ApiError> {
        loop {
            let st = self.state.lock().unwrap().clone();
            if !each(st) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    fn audio(&self, _: &Route, token: &str) -> Result<Box<dyn Read + Send>, ApiError> {
        if token != MOCK_TOKEN {
            return Err(ApiError::WrongToken);
        }
        // a quiet tone, endless
        Ok(Box::new(Tone(0)))
    }
}

struct Tone(u64);
impl Read for Tone {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_millis(20));
        let n = buf.len() / 2 * 2;
        for i in (0..n).step_by(2) {
            let t = self.0 as f64 / AUDIO_RATE as f64;
            let v = ((t * 440.0 * std::f64::consts::TAU).sin() * 2000.0) as i16;
            buf[i..i + 2].copy_from_slice(&v.to_le_bytes());
            self.0 += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn source_and_plan() {
        for s in Source::ALL {
            assert_eq!(Source::from_id(s.id()), Some(s));
        }
        assert_eq!(Source::from_id(" local\n"), Some(Source::Local));
        assert_eq!(Source::from_id("radio"), None);
        assert_eq!(plan(Source::Auto, true, true), Plan::Local);
        assert_eq!(plan(Source::Auto, true, false), Plan::Network);
        assert_eq!(plan(Source::Auto, false, true), Plan::Network);
        assert_eq!(plan(Source::Local, false, true), Plan::NoRadio);
        assert_eq!(plan(Source::Local, true, false), Plan::NoProgram);
        assert_eq!(plan(Source::Local, false, false), Plan::NoProgram);
        assert_eq!(plan(Source::Network, true, true), Plan::Network);
    }

    #[test]
    fn sdr_detection() {
        let root = std::env::temp_dir().join(format!("flatline-sdr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dev = |name: &str, vid: &str, pid: &str| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("idVendor"), format!("{vid}\n")).unwrap();
            std::fs::write(d.join("idProduct"), format!("{pid}\n")).unwrap();
        };
        assert!(!sdr_present(&root), "no tree, no radio");
        dev("1-1", "1d6b", "0002"); // a root hub
        dev("1-2", "0bda", "8153"); // a Realtek network adapter, not a radio
        assert!(!sdr_present(&root));
        dev("3-1", "0BDA", "2838");
        assert!(sdr_present(&root), "an RTL2832U, case ignored");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn radio_commands() {
        let (bin, share, data, state) = (Path::new("/b"), Path::new("/s"), Path::new("/d"), Path::new("/st"));
        let l = radio_launch(bin, share, data, state, false);
        assert_eq!(l.scanner.program, PathBuf::from("/usr/bin/nice"));
        assert_eq!(&l.scanner.args[..3], ["-n", "10", "/b/dogma"]);
        let has = |args: &[String], flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
        for (flag, value) in [("--bandas", "/s/bandas.toml"), ("--base", "/d/dogma.db"), ("--memorias", "/d/memorias.toml"), ("--ajustes", "/d/ajustes.toml"), ("--catalogo", "/s/catalogo.toml"), ("--atribuciones", "/s/atribuciones.toml")] {
            assert!(has(&l.scanner.args, flag, value), "scanner {flag}");
        }
        for f in ["--sin-pantalla", "--sin-turnos", "--sin-sondas"] {
            assert!(l.scanner.args.iter().any(|a| a == f), "{f}");
        }
        assert!(!l.scanner.args.iter().any(|a| a == "--sintetico"));
        assert!(has(&l.web.args, "--escucha", "127.0.0.1:8737"));
        assert!(has(&l.web.args, "--ficha-control-archivo", "/st/ficha-control"));
        assert!(has(&l.web.args, "--deck", "/d/deck"));
        assert!(l.web.args.iter().any(|a| a == "--sin-exploracion"));
        for a in ["--datos-de-vuelos", "--mapa", "--sin-ficha"] {
            assert!(!l.web.args.iter().any(|x| x == a), "{a} must never be passed");
        }
        // one private socket, the same for both
        let sock = ("DOGMA_SOCKET".to_owned(), "/st/dogma.sock".to_owned());
        assert!(l.scanner.env.contains(&sock) && l.web.env.contains(&sock));
        assert_eq!(l.make_token.args, ["--renovar-ficha-control", "--ficha-control-archivo", "/st/ficha-control"]);
        let syn = radio_launch(bin, share, data, state, true);
        let at = syn.scanner.args.iter().position(|a| a == "--sintetico").expect("synthetic");
        assert_eq!(syn.scanner.args[at + 1..], SYNTHETIC_SIGNALS);
    }

    use super::*;

    fn targets(tailnet: bool) -> Targets {
        Targets { lan: "http://lan".into(), tailnet: tailnet.then(|| "https://tail".into()) }
    }

    #[test]
    fn route_election() {
        // LAN answers (even 401): LAN, though the tailnet answers first
        let r = elect(&targets(true), |b: &str| {
            if b == "http://lan" {
                std::thread::sleep(Duration::from_millis(80));
                Ok(401)
            } else {
                Ok(200)
            }
        });
        assert_eq!(r.map(|r| r.kind), Some(RouteKind::Lan));
        // LAN fails: tailnet
        let r = elect(&targets(true), |b: &str| if b == "http://lan" { Err("no route".into()) } else { Ok(200) });
        assert_eq!(r, Some(Route { kind: RouteKind::Tailnet, base: "https://tail".into() }));
        // LAN silent past the deadline: tailnet, within the deadline
        let t0 = Instant::now();
        let r = elect(&targets(true), |b: &str| {
            if b == "http://lan" {
                std::thread::sleep(Duration::from_secs(5));
            }
            Ok(200)
        });
        assert_eq!(r.map(|r| r.kind), Some(RouteKind::Tailnet));
        assert!(t0.elapsed() < Duration::from_millis(2800), "{:?}", t0.elapsed());
        // nothing answers, or no tailnet configured and the LAN fails: none
        assert_eq!(elect(&targets(true), |_: &str| Err("x".into())), None);
        assert_eq!(elect(&targets(false), |_: &str| Err("x".into())), None);
    }

    #[test]
    fn config_and_errors() {
        let t = parse_targets("# deck\nlan = http://10.0.0.5:8737/\ntailnet = https://deck.example.net\nbogus = 1\ntailnet2 = ftp://x\n");
        assert_eq!(t, Targets { lan: "http://10.0.0.5:8737".into(), tailnet: Some("https://deck.example.net".into()) });
        assert_eq!(parse_targets(""), Targets { lan: DEFAULT_LAN.into(), tailnet: None });
        // a 401 only means a wrong token when one was sent
        assert_eq!(classify(401, "", false), ApiError::NeedToken);
        assert_eq!(classify(401, "", true), ApiError::WrongToken);
        assert_eq!(classify(403, r#"{"error":"Host ajeno"}"#, true), ApiError::Refused("Host ajeno".into()));
        assert_eq!(classify(503, r#"{"ok":false,"error":"busy: 2 streams"}"#, false), ApiError::Busy("busy: 2 streams".into()));
        assert_eq!(classify(400, "oops", true), ApiError::Http(400, "HTTP 400".into()));
        assert_eq!(parse_sse_line(r#"data: {"vuelta": 3}"#), Some(serde_json::json!({"vuelta": 3})));
        assert_eq!(parse_sse_line(": keepalive"), None);
    }

    #[test]
    fn token_file_is_private_and_forgettable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("flatline-dogma-test-{}", std::process::id()));
        // SAFETY: this test is the only one in the crate that reads XDG_CONFIG_HOME.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
        assert!(save_token("has space").is_err());
        save_token(" abc123 \n").unwrap();
        assert_eq!(load_token().as_deref(), Some("abc123"));
        let mode = std::fs::metadata(dir.join("flatline/dogma-ficha")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        forget_token();
        assert_eq!(load_token(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_text() {
        let m = Mock::default();
        let st = m.state.lock().unwrap().clone();
        let rows = status_rows(&st);
        let get = |k: &str| rows.iter().find(|(l, _)| l == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("GPS"), "no fix · 7 in view");
        assert_eq!(get("Listeners"), "0/2");
        assert_eq!(get("Scanner"), "all (10)");
        assert_eq!(get("Frequency"), "96.900 MHz");
        let fix = serde_json::json!({"gps_receptor": {"tipo_fix": "3D", "a_la_vista": 19, "en_uso": 10}});
        assert_eq!(gps_text(&fix), "3D · 10 in use");
        assert_eq!(bands_text(&serde_json::json!({"seleccion": {"todo": false, "planes": ["fm", "adsb"]}})), "fm adsb");
        assert_eq!(recent_contacts(&st)[2].0, "433.920 MHz · 433 · NEW");
        assert_eq!(squelch_text(Some(0.0)), "open");
        // the bulletin transcript is quoted as data
        let page = m.get(&m.elect().unwrap(), "boletines?limite=30", None).unwrap();
        let detail = bulletin_detail(&page["filas"][0]);
        assert!(detail.iter().any(|(l, v)| l == "Heard on air (quoted)" && v.starts_with("« ")));
        assert_eq!(bulletin_rows(&page)[0].2, "120 s · listo");
    }

    #[test]
    fn mock_control_and_step_batching() {
        let m = Mock::default();
        let r = m.elect().unwrap();
        assert_eq!(m.post(&r, "sintonizar", serde_json::json!({}), "wrong"), Err(ApiError::WrongToken));
        m.post(&r, "sintonizar", serde_json::json!({}), MOCK_TOKEN).unwrap();
        m.post(&r, "dial", serde_json::json!({"accion": "mover", "valor": 3}), MOCK_TOKEN).unwrap();
        let st = m.state.lock().unwrap().clone();
        assert_eq!(tuner(&st).unwrap().mhz, 97.2);
        let mut b = StepBatch::default();
        let t0 = Instant::now();
        b.add(1, t0);
        b.add(1, t0 + Duration::from_millis(50));
        b.add(-10, t0 + Duration::from_millis(100));
        assert_eq!(b.due(t0 + Duration::from_millis(120)), None);
        assert_eq!(b.due(t0 + Duration::from_millis(300)), Some(-8));
        assert_eq!(b.due(t0 + Duration::from_millis(900)), None);
        // the deck's cap
        b.add(5000, t0);
        assert_eq!(b.due(t0 + Duration::from_secs(1)), Some(MAX_MOVE));
    }
}
