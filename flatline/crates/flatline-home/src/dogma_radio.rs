//! Mini-Dogma's own radio: central-dogma's scanner (dogma) and API (dogma-web) run on this
//! device, on loopback, only while the app is open. Spec: vault Flatline/SPEC-mini-dogma.md.
//! Receive-only: an RTL2832U cannot transmit, and nothing here asks it to.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use flatline_core::dogma::{self, Launch};

/// How long the scanner gets to close the radio and the database after SIGINT.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long starting may take before giving up (the first start creates the database).
const START_WAIT: Duration = Duration::from_secs(20);

pub struct LocalRadio {
    scanner: Child,
    web: Child,
}

fn spawn(l: &Launch, log: &Path) -> std::io::Result<Child> {
    let out = OpenOptions::new().create(true).append(true).open(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(&l.program);
    cmd.args(&l.args).envs(l.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).stdout(out).stderr(err);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // if the UI dies, the radio stops with it (SIGINT: the scanner closes cleanly)
        // SAFETY: prctl is async-signal-safe and touches only the child being made
        unsafe {
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd.spawn()
}

/// The last lines of a log, for an error that says what happened.
fn tail(log: &Path, lines: usize) -> String {
    let Ok(f) = std::fs::File::open(log) else { return String::new() };
    let all: Vec<String> = BufReader::new(f).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join(" · ")
}

fn api_answers() -> bool {
    dogma::local_api_answers()
}

impl LocalRadio {
    /// Start both programs and wait until the API answers. Errors say what to do.
    pub fn start(synthetic: bool) -> Result<LocalRadio, String> {
        let (bin, share) = (PathBuf::from(dogma::RADIO_BIN_DIR), PathBuf::from(dogma::RADIO_SHARE_DIR));
        if !dogma::radio_installed(&bin) {
            return Err("the own radio is not installed: install the flatline-dogma-radio package".into());
        }
        let (data, state) = (dogma::radio_data_dir(), dogma::radio_state_dir());
        for d in [&data, &state, &data.join("capturas"), &data.join("escuchas"), &data.join("deck")] {
            std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700));
        }
        let launch = dogma::radio_launch(&bin, &share, &data, &state, synthetic);
        let (scanner_log, web_log) = (state.join("dogma.log"), state.join("dogma-web.log"));
        // the control token is born here, once; it is never printed
        if !dogma::local_token_path().exists() {
            let mut make = Command::new(&launch.make_token.program);
            make.args(&launch.make_token.args).envs(launch.make_token.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            let ok = make.status().map(|s| s.success()).unwrap_or(false);
            if !ok || !dogma::local_token_path().exists() {
                return Err(format!("could not create the own radio's control token in {}", state.display()));
            }
        }
        if api_answers() {
            return Err("something already answers on 127.0.0.1:8737: stop it (another dogma-web?) and try again".into());
        }
        let _ = std::fs::remove_file(state.join("dogma.sock"));
        eprintln!("flatline-home: dogma radio: starting{}", if synthetic { " (synthetic signals)" } else { "" });
        let mut scanner = spawn(&launch.scanner, &scanner_log).map_err(|e| format!("cannot start dogma: {e}"))?;
        let mut web = match spawn(&launch.web, &web_log) {
            Ok(c) => c,
            Err(e) => {
                stop_child(&mut scanner, true);
                return Err(format!("cannot start dogma-web: {e}"));
            }
        };
        let deadline = Instant::now() + START_WAIT;
        loop {
            if let Ok(Some(st)) = scanner.try_wait() {
                stop_child(&mut web, false);
                return Err(format!("the scanner stopped ({st}): {}", tail(&scanner_log, 3)));
            }
            if let Ok(Some(st)) = web.try_wait() {
                stop_child(&mut scanner, true);
                return Err(format!("dogma-web stopped ({st}): {}", tail(&web_log, 3)));
            }
            if state.join("dogma.sock").exists() && api_answers() {
                break;
            }
            if Instant::now() > deadline {
                stop_child(&mut web, false);
                stop_child(&mut scanner, true);
                return Err(format!("the own radio did not answer in {} s: {}", START_WAIT.as_secs(), tail(&scanner_log, 3)));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        eprintln!("flatline-home: dogma radio: up (scanner pid {}, api pid {})", scanner.id(), web.id());
        Ok(LocalRadio { scanner, web })
    }

    /// Both programs still running?
    pub fn alive(&mut self) -> bool {
        matches!(self.scanner.try_wait(), Ok(None)) && matches!(self.web.try_wait(), Ok(None))
    }

    /// The API first (it holds no state), then the scanner with SIGINT so it closes the radio
    /// and flushes the database.
    pub fn stop(mut self) {
        stop_child(&mut self.web, false);
        stop_child(&mut self.scanner, true);
        eprintln!("flatline-home: dogma radio: stopped");
    }
}

fn stop_child(c: &mut Child, gentle: bool) {
    if let Ok(Some(_)) = c.try_wait() {
        return;
    }
    let sig = if gentle { libc::SIGINT } else { libc::SIGTERM };
    // SAFETY: a plain kill(2) on our own child, which has not been reaped yet
    unsafe {
        libc::kill(c.id() as libc::pid_t, sig);
    }
    let deadline = Instant::now() + if gentle { STOP_GRACE } else { Duration::from_secs(3) };
    while Instant::now() < deadline {
        if let Ok(Some(_)) = c.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = c.kill();
    let _ = c.wait();
}
