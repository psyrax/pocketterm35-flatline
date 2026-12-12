//! Session supervisor. Only one program can own the display, so this alternates between the home
//! screen and the desktop compositor instead of nesting them.
//!
//! It does not count crashes: when home fails it exits with the same code, and the systemd unit
//! (packaging/flatline.service) restarts it and falls back to a getty after repeated failures.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use std::time::{Duration, Instant};

use flatline_core::system::{active_vt, switch_vt};
use flatline_core::HomeExit;

/// Wait while `cond` holds, checking every 250 ms; give up after `limit` if one is given.
fn wait_while(cond: impl Fn() -> bool, limit: Option<Duration>) {
    let start = Instant::now();
    while cond() && limit.is_none_or(|l| start.elapsed() < l) {
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn on_tty1() -> bool {
    // No VTs at all (development): behave as if always on tty1.
    active_vt().is_none_or(|vt| vt == "tty1")
}

/// Home is closed and another VT has (or is about to have) the screen: wait for tty1.
fn wait_for_tty1() {
    wait_while(on_tty1, Some(Duration::from_secs(2)));
    wait_while(|| !on_tty1(), None);
    eprintln!("flatline-session: back on tty1");
}

/// Sibling binary next to this executable, so an install in /usr/bin and a build in target/ both work.
fn sibling(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .map(|dir| dir.join(name))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn run(name: &str) -> Option<i32> {
    let path = sibling(name);
    match Command::new(&path).status() {
        Ok(status) => status.code(),
        Err(err) => {
            eprintln!("flatline-session: cannot start {}: {err}", path.display());
            Some(127)
        }
    }
}

fn main() -> ExitCode {
    loop {
        match HomeExit::from_code(run("flatline-home")) {
            HomeExit::ToConsole => {
                eprintln!("flatline-session: home asked for the console; leaving");
                return ExitCode::SUCCESS;
            }
            HomeExit::StartDesktop => {
                let code = run("flatline-wm");
                if code != Some(0) {
                    eprintln!("flatline-session: desktop ended with {code:?}; back to home");
                }
            }
            HomeExit::LaunchApp => match flatline_core::apps::take_request() {
                Ok(app) => {
                    eprintln!("flatline-session: starting {} ({})", app.id, app.program);
                    let started = std::time::Instant::now();
                    let (env, skipped) = app.launch_env();
                    if let Some(why) = skipped {
                        eprintln!("flatline-session: {why}");
                    }
                    match Command::new(app.program).args(app.args).envs(env).status() {
                        Ok(status) => eprintln!("flatline-session: {} ended ({status}) after {:.0?}; back to home", app.id, started.elapsed()),
                        Err(e) => eprintln!("flatline-session: cannot start {}: {e}; back to home", app.program),
                    }
                    // The app may have left the VT on another console (Ctrl+Alt+Fn): wait for tty1.
                    if !on_tty1() {
                        wait_for_tty1();
                    }
                }
                Err(e) => eprintln!("flatline-session: launch request: {e}; back to home"),
            },
            HomeExit::ToTerminal => match switch_vt(2) {
                Ok(()) => wait_for_tty1(),
                Err(e) => eprintln!("flatline-session: {e}; staying on home"),
            },
            // Switched away by hand (Ctrl+Alt+F2): home lost the display and exited. Not a crash.
            HomeExit::Failed(code) if !on_tty1() => {
                eprintln!("flatline-session: home exited with {code} after a switch to {}; waiting for tty1", active_vt().unwrap_or_default());
                wait_for_tty1();
            }
            HomeExit::Failed(code) => {
                eprintln!("flatline-session: home failed with exit code {code}");
                return ExitCode::from(u8::try_from(code).unwrap_or(1).max(1));
            }
        }
    }
}
