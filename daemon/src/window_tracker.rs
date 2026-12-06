//! Active-window tracking for per-application hardware profiles
//!
//! Reports the focused window's resource class so the daemon can apply a
//! per-app [`HardwareProfile`](crate::profiles::HardwareProfile). Each desktop
//! environment has its own proven source:
//!
//! - **KDE**: a persistent KWin script (loadScript + Script.run) connects to the
//!   activation signal and calls the daemon's `ReportActiveWindow` D-Bus method,
//!   the same loadScript/callDBus pipeline used for cursor positioning. Handles
//!   Plasma 6 (`windowActivated`/`activeWindow`) and Plasma 5
//!   (`clientActivated`/`activeClient`).
//! - **Hyprland**: reads the `activewindow` event from the `.socket2` event
//!   stream.
//! - **X11 / other**: watches `_NET_ACTIVE_WINDOW` with `xprop -spy`, then reads
//!   `WM_CLASS` when focus changes.
//!
//! Non-KDE sources push classes straight into the channel; KDE pushes via the
//! D-Bus method (which forwards into the same channel).
//!
//! SPDX-License-Identifier: GPL-3.0

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader as AsyncBufReader};
use tokio::process::{Child, ChildStdout, Command as AsyncCommand};
use tokio::sync::mpsc::UnboundedSender;

use crate::actions::detect_desktop;

/// Persistent KWin script that reports the active window's resource class on
/// every activation change. Stays resident after `run()` because it connects to
/// a workspace signal (unlike the one-shot cursor script).
pub const KWIN_ACTIVE_WINDOW_SCRIPT: &str = r#"
function reportActive(w) {
    if (w && w.resourceClass) {
        callDBus("org.kde.juhradialmx", "/org/kde/juhradialmx/Daemon",
                 "org.kde.juhradialmx.Daemon", "ReportActiveWindow",
                 String(w.resourceClass));
    }
}
if (typeof workspace.windowActivated !== "undefined") {
    // Plasma 6
    workspace.windowActivated.connect(reportActive);
    reportActive(workspace.activeWindow);
} else if (typeof workspace.clientActivated !== "undefined") {
    // Plasma 5
    workspace.clientActivated.connect(reportActive);
    reportActive(workspace.activeClient);
}
"#;

/// What the startup retry loop should do with a freshly built tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerDecision {
    Start,
    Wait,
    GiveUp,
}

/// Decide whether to bind the window tracker now (issue #138).
///
/// A session can publish `DISPLAY` before `XDG_CURRENT_DESKTOP`, so an
/// available tracker with an "unknown" desktop would bind the X11 xprop path
/// and never install the KDE scripts. Start only once the desktop is known,
/// or at once when the daemon's own environment already had a display (it was
/// started inside the session, where the process env is complete). After
/// `max_wait` fall back to whatever is available (bare window managers).
pub fn tracker_decision(
    desktop: &str,
    available: bool,
    env_from_process: bool,
    waited: std::time::Duration,
    max_wait: std::time::Duration,
) -> TrackerDecision {
    let timed_out = waited >= max_wait;
    if available && (desktop != "unknown" || env_from_process || timed_out) {
        return TrackerDecision::Start;
    }
    if timed_out {
        TrackerDecision::GiveUp
    } else {
        TrackerDecision::Wait
    }
}

/// Tracks the active window via the desktop-appropriate source.
pub struct WindowTracker {
    de: &'static str,
}

/// Set once the tracker is watching focus (read over D-Bus by Settings).
static TRACKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a window tracker is following focus in this session.
pub fn is_tracking() -> bool {
    TRACKING.load(std::sync::atomic::Ordering::Relaxed)
}

impl WindowTracker {
    /// Create a tracker bound to the detected desktop environment.
    pub fn new() -> Self {
        Self { de: detect_desktop() }
    }

    /// The detected desktop environment ("kde", "hyprland", ...).
    pub fn desktop(&self) -> &'static str {
        self.de
    }

    /// Whether a working active-window source exists for this environment.
    pub fn is_available(&self) -> bool {
        matches!(self.de, "kde" | "hyprland") || crate::actions::session_var("DISPLAY").is_some()
    }

    /// Run the tracker until `tx` is closed. Pushes each newly focused window's
    /// lowercased resource class into `tx`.
    ///
    /// KDE keeps the persistent KWin script installed (it feeds
    /// `ReportActiveWindow` → the same `tx`). Hyprland runs its loop on the
    /// blocking pool; X11 uses an async `xprop -spy` subprocess so it can stop
    /// the child promptly when the channel closes.
    pub async fn watch(self, tx: UnboundedSender<String>, kwin: crate::compositor::KWinAvailability) {
        match self.de {
            "kde" => {
                let owned = kwin.clone();
                keep_kwin_script_installed(
                    kwin,
                    || install_kwin_script(KWIN_ACTIVE_WINDOW_SCRIPT, KWIN_ACTIVE_WINDOW_PLUGIN),
                    move |installed| {
                        TRACKING.store(installed, std::sync::atomic::Ordering::Relaxed);
                        if installed {
                            tracing::info!("KWin active-window script installed (per-app hardware profiles)");
                        } else if owned.is_owned() {
                            tracing::warn!(
                                "Failed to install KWin active-window script; per-app hardware profiles inactive on KDE"
                            );
                        } else {
                            tracing::info!("KWin has not been seen on the bus yet; its active-window script is installed when it arrives");
                        }
                    },
                )
                .await;
            }
            "hyprland" => {
                TRACKING.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = tokio::task::spawn_blocking(move || hyprland_loop(tx)).await;
            }
            _ => {
                TRACKING.store(true, std::sync::atomic::Ordering::Relaxed);
                x11_watch_loop(tx).await;
            }
        }
    }
}

impl Default for WindowTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Keep a persistent KWin script installed: run `install` now, and again
/// each time KWin arrives on the bus. KWin holds a script loaded over D-Bus
/// only in memory, so a KWin that starts after the daemon (cold boot) or
/// restarts during the session has none of ours (issue #226). `install`
/// blocks (it shells out to dbus-send), so it runs on the blocking pool;
/// `report` gets the result of every attempt.
pub async fn keep_kwin_script_installed<I, R>(kwin: crate::compositor::KWinAvailability, install: I, mut report: R)
where
    I: Fn() -> bool + Clone + Send + 'static,
    R: FnMut(bool),
{
    let mut arrivals = kwin.arrivals();
    loop {
        // Arrivals up to here are covered by the attempt below; only one
        // that comes after this line asks for another.
        arrivals.borrow_and_update();
        let (kwin, install) = (kwin.clone(), install.clone());
        let installed = tokio::task::spawn_blocking(move || kwin.one_install_at_a_time(install)).await.unwrap_or(false);
        report(installed);
        if arrivals.changed().await.is_err() {
            return;
        }
    }
}

/// Load and run a KWin script via D-Bus, returning whether it started. Mirrors
/// the cursor-script pipeline (loadScript → Script.run). `pub(crate)` so other
/// persistent-script installers (e.g. cursor::watch_cursor_screen_kde) can
/// reuse it instead of duplicating the loadScript/Script.run dance.
/// Stable KWin plugin names: a daemon restart replaces its script instead of
/// adding one more copy (each copy reported every event again).
pub(crate) const KWIN_ACTIVE_WINDOW_PLUGIN: &str = "juhradialmx-active-window";
pub(crate) const KWIN_CURSOR_SCREEN_PLUGIN: &str = "juhradialmx-cursor-screen";

/// The dbus-send arguments that unload `plugin`, load `path` as it, and run
/// every loaded script that is not running yet.
fn kwin_script_calls(path: &str, plugin: &str) -> [Vec<String>; 3] {
    let call = |method: &str, args: &[String]| {
        let mut v = vec!["--session".into(), "--print-reply".into(), "--dest=org.kde.KWin".into(),
                         "/Scripting".into(), format!("org.kde.kwin.Scripting.{method}")];
        v.extend_from_slice(args);
        v
    };
    [call("unloadScript", &[format!("string:{plugin}")]),
     call("loadScript", &[format!("string:{path}"), format!("string:{plugin}")]),
     call("start", &[])]
}

pub(crate) fn install_kwin_script(script: &str, plugin: &str) -> bool {
    let mut temp_file = match tempfile::Builder::new().suffix(".js").tempfile() {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "Failed to create temp file for KWin script");
            return false;
        }
    };
    if let Err(e) = write!(temp_file, "{}", script) {
        tracing::warn!(error = %e, "Failed to write KWin script");
        return false;
    }
    let script_path = temp_file.path().to_string_lossy().to_string();
    let [unload, load, start] = kwin_script_calls(&script_path, plugin);
    // Not loaded yet is fine: unloadScript just answers false.
    let _ = Command::new("dbus-send").args(&unload).output();

    let load_output = match Command::new("dbus-send")
        .args(&load)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => {
            // The caller reports it: with KWin not on the bus yet this is
            // the expected first attempt at a cold boot, not a fault.
            tracing::debug!(plugin, "KWin did not load the script");
            return false;
        }
    };

    let stdout = String::from_utf8_lossy(&load_output.stdout);
    let script_id: Option<i32> = stdout
        .lines()
        .find(|line| line.contains("int32"))
        .and_then(|line| line.split_whitespace().last())
        .and_then(|s| s.parse().ok());

    let script_id = match script_id {
        Some(id) => id,
        None => {
            tracing::warn!("Failed to parse KWin script ID");
            return false;
        }
    };

    let ran = matches!(
        Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--dest=org.kde.KWin",
                &format!("/Scripting/Script{}", script_id),
                "org.kde.kwin.Script.run",
            ])
            .output(),
        Ok(o) if o.status.success()
    );
    // KWin numbers a script by its list size, so after scripts were unloaded
    // from the middle of the list the id can repeat a resident script's, and
    // Script<id>.run then reaches that one. Scripting.start runs every loaded
    // script that is not running yet, ours included.
    let _ = Command::new("dbus-send").args(&start).output();
    ran
}

/// Connect to the Hyprland `.socket2` event socket for this session.
fn hyprland_connect() -> Option<(PathBuf, UnixStream)> {
    // session_var, like detect_desktop: the branch that lands here is picked
    // from the session environment, so the signature comes from the same place.
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    hyprland_connect_in(
        &PathBuf::from(runtime).join("hypr"),
        crate::actions::session_var("HYPRLAND_INSTANCE_SIGNATURE").as_deref(),
    )
}

/// The event socket of the running Hyprland under its runtime directory
/// (`hypr_dir`, one directory per instance), connected: the instance the
/// session's signature names if it answers, otherwise the newest one that
/// does.
///
/// The signature is not a fact to rely on at daemon start: UWSM publishes it
/// after the desktop name (issue #216), many setups never export it to the
/// systemd user environment at all, and after a compositor restart or crash
/// the environment can still hold the previous one, whose directory and
/// socket file may still be there. A socket that accepts is the fact.
fn hyprland_connect_in(hypr_dir: &Path, signature: Option<&str>) -> Option<(PathBuf, UnixStream)> {
    let named = signature
        .filter(|s| !s.is_empty())
        .map(|s| hypr_dir.join(s).join(".socket2.sock"));
    let mut others: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(hypr_dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let socket = entry.ok()?.path().join(".socket2.sock");
            Some((socket.metadata().ok()?.modified().ok()?, socket))
        })
        .collect();
    others.sort_by_key(|(created, _)| std::cmp::Reverse(*created));
    named
        .into_iter()
        .chain(others.into_iter().map(|(_, socket)| socket))
        .find_map(|socket| UnixStream::connect(&socket).ok().map(|stream| (socket, stream)))
}

/// How often the window in front is asked for before giving up: right after
/// the event socket accepts, the request socket may not answer yet.
const HYPRLAND_ACTIVE_WINDOW_TRIES: u32 = 3;
const HYPRLAND_ACTIVE_WINDOW_PAUSE: Duration = Duration::from_millis(200);
/// How long one request waits for (more of) its reply.
const HYPRLAND_REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// The class of the window in front, from Hyprland's request socket (the
/// `.socket.sock` next to the event socket; one request per connection).
/// Asked again a few times when the socket does not answer; an answer without
/// a window (`{}`) is final.
fn hyprland_active_class(events: &Path) -> Option<String> {
    let reply = (0..HYPRLAND_ACTIVE_WINDOW_TRIES).find_map(|attempt| {
        if attempt > 0 {
            std::thread::sleep(HYPRLAND_ACTIVE_WINDOW_PAUSE);
        }
        hyprland_active_window_reply(events, HYPRLAND_REPLY_TIMEOUT)
    })?;
    parse_hyprland_active_class(&reply)
}

/// One `j/activewindow` request: the reply as soon as it is a whole JSON
/// value, `None` when nothing came. Hyprland keeps the connection open after it has answered, so
/// reading to the end of the stream only ever ends in the timeout (issue
/// #216), and it serves this socket on its main thread, so the connection is
/// closed the moment the reply is complete.
fn hyprland_active_window_reply(events: &Path, timeout: Duration) -> Option<String> {
    use std::io::Read;
    let mut stream = UnixStream::connect(events.with_file_name(".socket.sock")).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream.write_all(b"j/activewindow").ok()?;
    let mut reply = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(read) if read > 0 => reply.extend_from_slice(&chunk[..read]),
            // End of stream or timeout: whatever came is the answer (text
            // that is not JSON, such as an error message, is not asked for
            // again); nothing at all is no answer.
            _ => return (!reply.is_empty()).then(|| String::from_utf8_lossy(&reply).into_owned()),
        }
        if serde_json::from_slice::<serde_json::Value>(&reply).is_ok() {
            return String::from_utf8(reply).ok();
        }
    }
}

/// `j/activewindow` answers a JSON object with the window's `class`, or `{}`.
fn parse_hyprland_active_class(reply: &str) -> Option<String> {
    let window: serde_json::Value = serde_json::from_str(reply).ok()?;
    let class = window.get("class")?.as_str()?.trim().to_lowercase();
    (!class.is_empty()).then_some(class)
}

/// Blocking Hyprland event loop: parses `activewindow>>CLASS,TITLE` lines and
/// pushes the class. Reconnects with backoff until `tx` closes.
fn hyprland_loop(tx: UnboundedSender<String>) {
    hyprland_loop_with(tx, hyprland_connect, Duration::from_secs(2));
}

/// [`hyprland_loop`] with the socket lookup and the retry pause injected.
fn hyprland_loop_with(
    tx: UnboundedSender<String>,
    connect: impl Fn() -> Option<(PathBuf, UnixStream)>,
    retry: Duration,
) {
    let mut warned = false;
    loop {
        if tx.is_closed() {
            return;
        }
        // Hyprland may not be up yet when the daemon starts (issue #216):
        // look for a running instance again each round instead of giving up
        // for the daemon's lifetime.
        let Some((path, stream)) = connect() else {
            if !warned {
                tracing::warn!("No running Hyprland answers on its event socket yet; window tracking starts when one does");
                warned = true;
            }
            std::thread::sleep(retry);
            continue;
        };
        tracing::info!("Connected to Hyprland event socket (per-app hardware profiles)");
        // The event socket only reports changes: send the window in front
        // now, like KWin's and xprop's first report, so the first switch
        // after start is a real one.
        if let Some(class) = hyprland_active_class(&path) {
            if tx.send(class).is_err() {
                return;
            }
        }
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if let Some(rest) = line.strip_prefix("activewindow>>") {
                let class = rest.split(',').next().unwrap_or("").trim().to_lowercase();
                if !class.is_empty() && tx.send(class).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(retry);
    }
}

const XPROP_RESTART_DELAY: Duration = Duration::from_secs(2);
const XPROP_QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const XPROP_CLASS_OUTPUT_LIMIT: usize = 16 * 1024;

/// Watch the X11 root window for focus changes with one persistent `xprop -spy`
/// process. The watcher is restarted with a bounded delay after EOF or failure,
/// and is explicitly killed and reaped when the receiver closes.
async fn x11_watch_loop(tx: UnboundedSender<String>) {
    x11_watch_loop_with_program(tx, PathBuf::from("xprop"), XPROP_RESTART_DELAY).await;
}

async fn x11_watch_loop_with_program(
    tx: UnboundedSender<String>,
    xprop_program: PathBuf,
    restart_delay: Duration,
) {
    let mut last_class = String::new();
    let mut last_active_id = None;

    loop {
        if tx.is_closed() {
            return;
        }

        let mut command = AsyncCommand::new(&xprop_program);
        command
            .args(["-root", "-spy", "_NET_ACTIVE_WINDOW"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        match command.spawn() {
            Ok(mut child) => {
                let Some(stdout) = child.stdout.take() else {
                    tracing::warn!("xprop watcher stdout unavailable; retrying");
                    stop_child(&mut child).await;
                    if wait_for_retry_or_close(&tx, restart_delay).await {
                        return;
                    }
                    continue;
                };

                tracing::debug!("Started X11 active-window watcher with xprop -spy");
                let mut lines = AsyncBufReader::new(stdout).lines();

                loop {
                    let line = tokio::select! {
                        _ = tx.closed() => {
                            stop_child(&mut child).await;
                            return;
                        }
                        line = lines.next_line() => line,
                    };

                    let line = match line {
                        Ok(Some(line)) => line,
                        Ok(None) => {
                            tracing::debug!("xprop watcher reached EOF; retrying");
                            break;
                        }
                        Err(error) => {
                            tracing::debug!(%error, "Failed to read xprop watcher output; retrying");
                            break;
                        }
                    };

                    let Some(win_id) = parse_active_window_id(&line) else {
                        tracing::debug!(line = %line, "Ignoring malformed xprop active-window line");
                        continue;
                    };

                    if last_active_id == Some(win_id) {
                        continue;
                    }
                    // A null focus is a successful transition by itself and
                    // resets deduplication so the previous window is queried if
                    // it becomes active again.
                    if win_id == 0 {
                        last_active_id = Some(0);
                        continue;
                    }
                    let win_id_arg = format!("0x{win_id:x}");

                    let class = x11_window_class(&xprop_program, &win_id_arg, &tx).await;
                    if tx.is_closed() {
                        stop_child(&mut child).await;
                        return;
                    }

                    if let Some(class) = class {
                        // Cache nonzero IDs only after WM_CLASS succeeds. A
                        // transient failure must leave the same ID retryable,
                        // including when the spy process restarts.
                        last_active_id = Some(win_id);
                        if class == last_class {
                            continue;
                        }
                        last_class = class.clone();
                        if tx.send(class).is_err() {
                            stop_child(&mut child).await;
                            return;
                        }
                    }
                }

                // EOF normally means xprop exited. If it only closed stdout,
                // stop it rather than waiting forever and blocking the restart.
                stop_child(&mut child).await;
            }
            Err(error) => {
                tracing::debug!(%error, "Failed to start xprop watcher; retrying");
            }
        }

        if wait_for_retry_or_close(&tx, restart_delay).await {
            return;
        }
    }
}

async fn wait_for_retry_or_close(tx: &UnboundedSender<String>, delay: Duration) -> bool {
    tokio::select! {
        _ = tx.closed() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

async fn stop_child(child: &mut Child) {
    match child.try_wait() {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(error) => tracing::debug!(%error, "Failed to inspect xprop process before shutdown"),
    }

    if let Err(error) = child.start_kill() {
        tracing::debug!(%error, "Failed to stop xprop process");
    }
    if let Err(error) = child.wait().await {
        tracing::debug!(%error, "Failed to reap stopped xprop process");
    }
}

/// Extract a syntactically valid X11 window ID from an `_NET_ACTIVE_WINDOW` line.
/// Zero is retained as a focus transition, but is never queried for `WM_CLASS`.
fn parse_active_window_id(text: &str) -> Option<u64> {
    let win_id = text.split_whitespace().last()?;
    let hex = win_id.strip_prefix("0x")?;
    if hex.is_empty() || hex.chars().any(|c| !c.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// Query a focused window's WM_CLASS via xprop. Returns the lowercased class.
/// The helper is explicitly killed and reaped on timeout or receiver closure so
/// cancelling the watcher cannot leave a zombie behind.
async fn x11_window_class(
    xprop_program: &Path,
    win_id: &str,
    tx: &UnboundedSender<String>,
) -> Option<String> {
    let mut command = AsyncCommand::new(xprop_program);
    command
        .args(["-id", win_id, "WM_CLASS"])
        .stdout(Stdio::piped())
        // `Command::output` captured and discarded stderr. Keep it suppressed
        // without a second pipe that a noisy helper could fill and deadlock.
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, window_id = win_id, "Failed to query X11 WM_CLASS");
            return None;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        tracing::debug!(window_id = win_id, "xprop WM_CLASS stdout unavailable");
        stop_child(&mut child).await;
        return None;
    };

    let query = async { tokio::join!(child.wait(), read_xprop_class_output(stdout)) };
    let (status, stdout) = match tokio::select! {
        _ = tx.closed() => None,
        result = tokio::time::timeout(XPROP_QUERY_TIMEOUT, query) => Some(result),
    } {
        None => {
            stop_child(&mut child).await;
            return None;
        }
        Some(Err(_)) => {
            tracing::debug!(window_id = win_id, "Timed out querying X11 WM_CLASS");
            stop_child(&mut child).await;
            return None;
        }
        Some(Ok(result)) => result,
    };

    let status = match status {
        Ok(status) => status,
        Err(error) => {
            tracing::debug!(%error, window_id = win_id, "Failed to wait for X11 WM_CLASS helper");
            stop_child(&mut child).await;
            return None;
        }
    };
    let stdout = match stdout {
        Ok(stdout) => stdout,
        Err(error) => {
            tracing::debug!(%error, window_id = win_id, "Failed to read X11 WM_CLASS output");
            return None;
        }
    };

    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&stdout);
    parse_wm_class(&text)
}

/// Drain the helper's stdout to EOF while retaining only the small prefix that
/// can contain one WM_CLASS response. Draining prevents a full pipe from
/// blocking the child before `wait`, while the cap avoids unbounded allocation.
async fn read_xprop_class_output(mut stdout: ChildStdout) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::with_capacity(256);
    let mut buffer = [0_u8; 1024];
    loop {
        let read = stdout.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let retained = read.min(XPROP_CLASS_OUTPUT_LIMIT.saturating_sub(output.len()));
        output.extend_from_slice(&buffer[..retained]);
    }
    Ok(output)
}

/// Extract the class (second quoted field) from an `xprop WM_CLASS` line.
fn parse_wm_class(text: &str) -> Option<String> {
    let quoted: Vec<&str> = text.split('"').collect();
    // ["WM_CLASS... = ", instance, ", ", class, ""]
    let class = if quoted.len() >= 4 {
        quoted[3]
    } else if quoted.len() >= 2 {
        quoted[1]
    } else {
        return None;
    };
    let class = class.trim();
    if class.is_empty() {
        None
    } else {
        Some(class.to_lowercase())
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn tracker_waits_for_the_desktop_when_display_comes_first() {
        use std::time::Duration;
        let max = Duration::from_secs(180);
        // DISPLAY published, XDG_CURRENT_DESKTOP not yet (#138 edge).
        assert_eq!(
            tracker_decision("unknown", true, false, Duration::from_secs(4), max),
            TrackerDecision::Wait
        );
        assert_eq!(
            tracker_decision("kde", true, false, Duration::from_secs(6), max),
            TrackerDecision::Start
        );
    }

    #[test]
    fn a_kwin_script_replaces_its_own_earlier_copy() {
        let [unload, load, start] = kwin_script_calls("/tmp/x.js", KWIN_CURSOR_SCREEN_PLUGIN);
        // start runs every loaded script that is not running, whatever id
        // KWin gave ours (ids are list sizes and can repeat a resident one's).
        assert_eq!(start.last().unwrap(), "org.kde.kwin.Scripting.start");
        assert_eq!(unload.last().unwrap(), "string:juhradialmx-cursor-screen");
        assert!(unload.iter().any(|a| a == "org.kde.kwin.Scripting.unloadScript"));
        assert_eq!(&load[load.len() - 2..], ["string:/tmp/x.js", "string:juhradialmx-cursor-screen"]);
        assert_ne!(KWIN_ACTIVE_WINDOW_PLUGIN, KWIN_CURSOR_SCREEN_PLUGIN);
    }

    #[test]
    fn tracker_starts_at_once_inside_the_session_and_falls_back_after_the_window() {
        use std::time::Duration;
        let max = Duration::from_secs(180);
        assert_eq!(
            tracker_decision("unknown", true, true, Duration::ZERO, max),
            TrackerDecision::Start
        );
        assert_eq!(
            tracker_decision("unknown", true, false, max, max),
            TrackerDecision::Start
        );
        assert_eq!(
            tracker_decision("unknown", false, false, max, max),
            TrackerDecision::GiveUp
        );
        assert_eq!(
            tracker_decision("unknown", false, false, Duration::from_secs(1), max),
            TrackerDecision::Wait
        );
    }
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    static XPROP_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn write_executable(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    async fn wait_for_log_lines(path: &Path, prefix: &str, count: usize) -> String {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let log = fs::read_to_string(path).unwrap_or_default();
                if log.lines().filter(|line| line.starts_with(prefix)).count() >= count {
                    return log;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed out waiting for fake xprop log")
    }

    #[test]
    fn kwin_script_handles_both_plasma_versions() {
        assert!(KWIN_ACTIVE_WINDOW_SCRIPT.contains("windowActivated"));
        assert!(KWIN_ACTIVE_WINDOW_SCRIPT.contains("activeWindow"));
        assert!(KWIN_ACTIVE_WINDOW_SCRIPT.contains("clientActivated"));
        assert!(KWIN_ACTIVE_WINDOW_SCRIPT.contains("activeClient"));
        assert!(KWIN_ACTIVE_WINDOW_SCRIPT.contains("ReportActiveWindow"));
    }

    #[test]
    fn parse_wm_class_extracts_class_field() {
        let line = "WM_CLASS(STRING) = \"navigator\", \"firefox\"";
        assert_eq!(parse_wm_class(line), Some("firefox".to_string()));
    }

    #[test]
    fn parse_wm_class_single_field() {
        let line = "WM_CLASS(STRING) = \"konsole\"";
        assert_eq!(parse_wm_class(line), Some("konsole".to_string()));
    }

    #[test]
    fn parse_wm_class_empty_is_none() {
        assert_eq!(parse_wm_class("WM_CLASS(STRING) = "), None);
    }

    #[test]
    fn parse_active_window_id_handles_valid_null_and_malformed_ids() {
        let line = "_NET_ACTIVE_WINDOW(WINDOW): window id # 0x1c00007";
        assert_eq!(parse_active_window_id(line), Some(0x1c00007));
        assert_eq!(
            parse_active_window_id("_NET_ACTIVE_WINDOW: not found."),
            None
        );
        assert_eq!(parse_active_window_id("window id # 0x0"), Some(0));
        assert_eq!(parse_active_window_id("window id # 0xnothex"), None);
    }

    #[tokio::test]
    async fn x11_window_class_reaps_helper_after_timeout() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let pid_path = temp.path().join("query.pid");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "-id" ] && [ "$3" = "WM_CLASS" ]; then
    printf '%s\n' "$$" > '{}'
    exec sleep 3600
fi
exit 64
"#,
                pid_path.display()
            ),
        );

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            tokio::time::timeout(
                XPROP_QUERY_TIMEOUT + Duration::from_secs(2),
                x11_window_class(&script, "0x400001", &tx),
            )
            .await
            .expect("WM_CLASS query did not honor its timeout"),
            None
        );

        let query_pid = fs::read_to_string(&pid_path)
            .expect("fake xprop did not record its PID")
            .trim()
            .parse::<u32>()
            .unwrap();
        assert!(
            !PathBuf::from(format!("/proc/{query_pid}")).exists(),
            "timed-out WM_CLASS helper was not reaped"
        );
    }

    #[tokio::test]
    async fn x11_window_class_drains_large_success_output_before_waiting() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let pid_path = temp.path().join("query.pid");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "-id" ] && [ "$3" = "WM_CLASS" ]; then
    printf '%s\n' "$$" > '{}'
    printf '%s\n' 'WM_CLASS(STRING) = "navigator", "Firefox"'
    payload='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
    count=0
    while [ "$count" -lt 16384 ]; do
        printf '%s' "$payload"
        count=$((count + 1))
    done
    exit 0
fi
exit 64
"#,
                pid_path.display()
            ),
        );

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(
            tokio::time::timeout(
                XPROP_QUERY_TIMEOUT + Duration::from_secs(1),
                x11_window_class(&script, "0x400003", &tx),
            )
            .await
            .expect("successful WM_CLASS helper blocked while writing large stdout"),
            Some("firefox".to_string())
        );

        let query_pid = fs::read_to_string(&pid_path)
            .expect("fake xprop did not record its PID")
            .trim()
            .parse::<u32>()
            .unwrap();
        assert!(
            !PathBuf::from(format!("/proc/{query_pid}")).exists(),
            "successful large-output WM_CLASS helper was not reaped"
        );
    }

    #[tokio::test]
    async fn x11_window_class_reaps_blocked_helper_when_receiver_closes() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let log_path = temp.path().join("xprop.log");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
LOG='{}'
if [ "$1" = "-id" ] && [ "$3" = "WM_CLASS" ]; then
    printf 'query %s\n' "$$" >> "$LOG"
    exec sleep 3600
fi
exit 64
"#,
                log_path.display()
            ),
        );

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let query = x11_window_class(&script, "0x400002", &tx);
        tokio::pin!(query);
        let log = tokio::select! {
            log = wait_for_log_lines(&log_path, "query ", 1) => log,
            class = &mut query => panic!("WM_CLASS helper exited before receiver close: {class:?}"),
        };
        let query_pid = log
            .lines()
            .find_map(|line| line.strip_prefix("query "))
            .unwrap()
            .parse::<u32>()
            .unwrap();

        drop(rx);
        assert_eq!(query.await, None);
        assert!(
            !PathBuf::from(format!("/proc/{query_pid}")).exists(),
            "receiver-close WM_CLASS helper was not reaped"
        );
    }

    #[tokio::test]
    async fn x11_watcher_deduplicates_active_ids_tracks_null_transition_and_stops_spy() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let log_path = temp.path().join("xprop.log");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
LOG='{}'
if [ "$1" = "-root" ] && [ "$2" = "-spy" ] && [ "$3" = "_NET_ACTIVE_WINDOW" ]; then
    printf 'spy %s\n' "$$" >> "$LOG"
    printf '%s\n' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x100001' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x100001' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x100002' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x0' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x100002' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x100003'
    exec sleep 3600
fi
if [ "$1" = "-id" ] && [ "$3" = "WM_CLASS" ]; then
    printf 'query %s\n' "$2" >> "$LOG"
    if [ "$2" = "0x100001" ]; then
        printf '%s\n' 'WM_CLASS(STRING) = "navigator", "Firefox"'
    else
        printf '%s\n' 'WM_CLASS(STRING) = "chromium", "Chromium"'
    fi
    exit 0
fi
exit 64
"#,
                log_path.display()
            ),
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = tokio::spawn(x11_watch_loop_with_program(
            tx,
            script,
            Duration::from_millis(10),
        ));

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap(),
            Some("firefox".to_string())
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap(),
            Some("chromium".to_string())
        );

        let log = wait_for_log_lines(&log_path, "query ", 4).await;
        assert_eq!(
            log.lines().filter(|line| line.starts_with("spy ")).count(),
            1
        );
        assert_eq!(
            log.lines()
                .filter(|line| line.starts_with("query "))
                .count(),
            4
        );
        assert_eq!(
            log.lines().filter(|line| *line == "query 0x100001").count(),
            1,
            "repeated identical active IDs must issue one WM_CLASS query"
        );
        assert_eq!(
            log.lines().filter(|line| *line == "query 0x100002").count(),
            2,
            "0x0 must reset active-ID deduplication before the window returns"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "unchanged WM_CLASS should not be sent twice"
        );

        let spy_pid = log
            .lines()
            .find_map(|line| line.strip_prefix("spy "))
            .unwrap()
            .parse::<u32>()
            .unwrap();
        drop(rx);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watcher did not stop after receiver closed")
            .unwrap();
        assert!(
            !PathBuf::from(format!("/proc/{spy_pid}")).exists(),
            "xprop -spy process was not reaped"
        );
    }

    #[tokio::test]
    async fn x11_watcher_retries_same_active_id_after_transient_class_query_failure() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let log_path = temp.path().join("xprop.log");
        let query_count_path = temp.path().join("query-count");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
LOG='{}'
QUERY_COUNT='{}'
if [ "$1" = "-root" ] && [ "$2" = "-spy" ] && [ "$3" = "_NET_ACTIVE_WINDOW" ]; then
    printf 'spy %s\n' "$$" >> "$LOG"
    printf '%s\n' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x300001' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x300001' \
        '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x300001'
    exec sleep 3600
fi
if [ "$1" = "-id" ] && [ "$3" = "WM_CLASS" ]; then
    printf 'query %s\n' "$2" >> "$LOG"
    count=$(cat "$QUERY_COUNT" 2>/dev/null || printf '0')
    count=$((count + 1))
    printf '%s' "$count" > "$QUERY_COUNT"
    if [ "$count" -eq 1 ]; then
        exit 1
    fi
    printf '%s\n' 'WM_CLASS(STRING) = "code", "Code"'
    exit 0
fi
exit 64
"#,
                log_path.display(),
                query_count_path.display()
            ),
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = tokio::spawn(x11_watch_loop_with_program(
            tx,
            script,
            Duration::from_millis(10),
        ));

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("same-ID retry did not recover after transient WM_CLASS failure"),
            Some("code".to_string())
        );

        let log = wait_for_log_lines(&log_path, "query ", 2).await;
        assert_eq!(
            log.lines().filter(|line| *line == "query 0x300001").count(),
            2,
            "the failed query must be retried once, then the successful ID must dedupe"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "the duplicate after a successful query must not emit again"
        );

        let spy_pid = log
            .lines()
            .find_map(|line| line.strip_prefix("spy "))
            .unwrap()
            .parse::<u32>()
            .unwrap();
        drop(rx);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watcher did not stop after receiver closed")
            .unwrap();
        assert!(
            !PathBuf::from(format!("/proc/{spy_pid}")).exists(),
            "xprop -spy process was not reaped"
        );
    }

    #[tokio::test]
    async fn x11_watcher_restarts_after_spy_eof() {
        let _guard = XPROP_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-xprop");
        let log_path = temp.path().join("xprop.log");
        write_executable(
            &script,
            &format!(
                r#"#!/bin/sh
LOG='{}'
if [ "$1" = "-root" ] && [ "$2" = "-spy" ]; then
    printf 'spy %s\n' "$$" >> "$LOG"
    printf '%s\n' '_NET_ACTIVE_WINDOW(WINDOW): window id # 0x200001'
    exit 0
fi
if [ "$1" = "-id" ]; then
    printf '%s\n' 'WM_CLASS(STRING) = "terminal", "Konsole"'
    exit 0
fi
exit 64
"#,
                log_path.display()
            ),
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = tokio::spawn(x11_watch_loop_with_program(
            tx,
            script,
            Duration::from_millis(10),
        ));

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap(),
            Some("konsole".to_string())
        );
        let log = wait_for_log_lines(&log_path, "spy ", 2).await;
        assert!(log.lines().filter(|line| line.starts_with("spy ")).count() >= 2);

        drop(rx);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watcher did not stop during restart cycle")
            .unwrap();
    }

    #[test]
    fn hyprland_activewindow_line_parses() {
        let line = "activewindow>>firefox,Mozilla Firefox";
        let rest = line.strip_prefix("activewindow>>").unwrap();
        let class = rest.split(',').next().unwrap().trim().to_lowercase();
        assert_eq!(class, "firefox");
    }

    #[test]
    fn hyprland_active_window_reply_gives_the_class() {
        assert_eq!(
            parse_hyprland_active_class(r#"{"address": "0x55", "class": "Firefox", "title": "x"}"#).as_deref(),
            Some("firefox")
        );
        assert_eq!(parse_hyprland_active_class("{}"), None, "no window in front");
        assert_eq!(parse_hyprland_active_class(r#"{"class": ""}"#), None);
        assert_eq!(parse_hyprland_active_class("unknown request"), None);
    }

    // --- Hyprland at startup (issue #216) ---

    /// A stand-in for Hyprland's request socket (`.socket.sock`). Each entry
    /// of `replies` serves one connection: `None` hangs up without a word,
    /// `Some(text)` writes it and then KEEPS THE CONNECTION OPEN, as Hyprland
    /// does. Returns the path of the event socket next to it and a counter of
    /// the connections served.
    fn hyprland_request_socket(
        dir: &Path,
        replies: Vec<Option<&'static str>>,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::os::unix::net::UnixListener::bind(dir.join(".socket.sock")).unwrap();
        let served = std::sync::Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept() else { return };
                count.fetch_add(1, Ordering::SeqCst);
                let Some(text) = reply else { continue };
                let mut request = [0u8; 64];
                let n = stream.read(&mut request).unwrap_or(0);
                assert_eq!(&request[..n], b"j/activewindow");
                // "|" in the text: the reply arrives in two writes.
                for part in text.split('|') {
                    stream.write_all(part.as_bytes()).unwrap();
                    std::thread::sleep(Duration::from_millis(30));
                }
                open.push(stream);
            }
            std::thread::sleep(Duration::from_secs(5));
        });
        (dir.join(".socket2.sock"), served)
    }

    /// The stand-in keeps the connection open for 5 s and the reader would
    /// wait 30 s for more: a reply taken when it is complete comes back far
    /// inside either.
    #[test]
    fn hyprland_reply_is_taken_without_waiting_for_the_socket_to_close() {
        let temp = tempfile::tempdir().unwrap();
        let (events, served) =
            hyprland_request_socket(temp.path(), vec![Some(r#"{"address": "0x55", "class": "SS14.Loader"}"#)]);
        let started = std::time::Instant::now();
        let reply = hyprland_active_window_reply(&events, Duration::from_secs(30)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(3), "waited {:?} for the connection to close", started.elapsed());
        assert_eq!(parse_hyprland_active_class(&reply).as_deref(), Some("ss14.loader"));
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn hyprland_no_window_in_front_is_answered_at_once_and_not_asked_again() {
        let temp = tempfile::tempdir().unwrap();
        let (events, served) = hyprland_request_socket(temp.path(), vec![Some("{}"), Some("{}")]);
        assert_eq!(hyprland_active_class(&events), None);
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1, "an answer without a window is final");
    }

    #[test]
    fn hyprland_first_query_is_asked_again_when_the_request_socket_is_not_ready() {
        let temp = tempfile::tempdir().unwrap();
        let (events, served) =
            hyprland_request_socket(temp.path(), vec![None, Some(r#"{"class": "kitty"}"#)]);
        assert_eq!(hyprland_active_class(&events).as_deref(), Some("kitty"));
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// The reply is complete when it parses, not when the first bytes arrive.
    #[test]
    fn hyprland_reply_that_arrives_in_two_writes_is_read_whole() {
        let temp = tempfile::tempdir().unwrap();
        let (events, served) =
            hyprland_request_socket(temp.path(), vec![Some(r#"{"address": "0x55", "cla|ss": "Kitty"}"#)]);
        assert_eq!(hyprland_active_class(&events).as_deref(), Some("kitty"));
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// One directory per Hyprland instance with its event socket. The
    /// instance is running for as long as the returned listener lives; drop
    /// it and the socket file stays behind, refusing connections, as after a
    /// crash.
    fn hyprland_instance(hypr_dir: &Path, signature: &str) -> (PathBuf, std::os::unix::net::UnixListener) {
        let dir = hypr_dir.join(signature);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join(".socket2.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        // Creation times apart, whatever the clock's resolution.
        std::thread::sleep(Duration::from_millis(20));
        (socket, listener)
    }

    fn connected(hypr_dir: &Path, signature: Option<&str>) -> Option<PathBuf> {
        hyprland_connect_in(hypr_dir, signature).map(|(socket, _)| socket)
    }

    #[test]
    fn hyprland_instance_is_the_one_the_signature_names() {
        let temp = tempfile::tempdir().unwrap();
        let (named, _named_running) = hyprland_instance(temp.path(), "aaaa_1_1");
        let (_newer, _newer_running) = hyprland_instance(temp.path(), "bbbb_2_2");
        assert_eq!(connected(temp.path(), Some("aaaa_1_1")), Some(named));
    }

    /// At daemon start the session may not have published the signature yet
    /// (UWSM), may never export it to systemd, or may still hold the one of an
    /// earlier compositor: the running instance is found all the same.
    #[test]
    fn hyprland_instance_is_found_without_a_usable_signature() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(connected(temp.path(), None), None, "Hyprland is not up yet");
        assert_eq!(connected(&temp.path().join("missing"), None), None);
        let (_old, _old_running) = hyprland_instance(temp.path(), "old_1_1");
        let (running, _running) = hyprland_instance(temp.path(), "new_2_2");
        assert_eq!(connected(temp.path(), None), Some(running.clone()), "no signature: the newest instance");
        assert_eq!(connected(temp.path(), Some("")), Some(running.clone()), "an empty signature is none");
        assert_eq!(connected(temp.path(), Some("gone_0_0")), Some(running), "a signature whose instance is gone");
    }

    /// A crashed Hyprland leaves its directory and socket file behind. The
    /// file is there but nobody answers: the instance that does is used,
    /// whether the dead one is the one the signature names or just the newest.
    #[test]
    fn hyprland_instance_that_does_not_answer_is_passed_over() {
        let temp = tempfile::tempdir().unwrap();
        let (live, _live_running) = hyprland_instance(temp.path(), "live_1_1");
        let (crashed, crashed_running) = hyprland_instance(temp.path(), "crashed_2_2");
        drop(crashed_running);
        assert!(crashed.exists(), "the socket file outlives the instance");
        assert_eq!(connected(temp.path(), Some("crashed_2_2")), Some(live.clone()), "named by a stale signature");
        assert_eq!(connected(temp.path(), None), Some(live), "newest, but dead");
        let only_dead = tempfile::tempdir().unwrap();
        drop(hyprland_instance(only_dead.path(), "dead_1_1"));
        assert_eq!(connected(only_dead.path(), Some("dead_1_1")), None);
    }

    /// An answer that is not JSON is still an answer: it is not asked again.
    #[test]
    fn hyprland_reply_that_is_not_json_is_final() {
        let temp = tempfile::tempdir().unwrap();
        let (events, served) =
            hyprland_request_socket(temp.path(), vec![Some("unknown request"), Some(r#"{"class": "kitty"}"#)]);
        assert_eq!(hyprland_active_class(&events), None);
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// With UWSM the instance signature reaches the session environment after
    /// the daemon has started: the loop keeps asking instead of giving up.
    #[test]
    fn hyprland_loop_waits_for_a_signature_that_arrives_late() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp.path().join(".socket2.sock");
        let listener = std::os::unix::net::UnixListener::bind(&events).unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            stream.write_all(b"activewindow>>SS14.Loader,Space Station 14\n").unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                hyprland_loop_with(
                    tx,
                    || {
                        (asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2)
                            .then(|| (events.clone(), UnixStream::connect(&events).unwrap()))
                    },
                    Duration::from_millis(10),
                );
            });
            assert_eq!(rx.blocking_recv().as_deref(), Some("ss14.loader"));
            rx.close();
        });
        assert!(asked.load(std::sync::atomic::Ordering::SeqCst) >= 3);
    }
}
