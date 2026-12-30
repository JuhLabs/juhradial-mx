//! The persistent KWin scripts follow KWin: KWin holds a script loaded over
//! D-Bus only in memory, so one that starts after the daemon, or restarts
//! during the session, has none of ours until they are installed again
//! (issue #226).

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use juhradiald::compositor::{run_kwin_watcher, KWinAvailability};
use juhradiald::window_tracker::keep_kwin_script_installed;
use zbus::{connection::Builder, interface, object_server::SignalEmitter};

const KWIN: &str = "org.kde.KWin";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// The bus daemon's view of who owns KWin's name, set by the test.
struct SessionBus {
    kwin_owned: Arc<AtomicBool>,
    queries: Arc<AtomicUsize>,
}

#[interface(name = "org.freedesktop.DBus")]
impl SessionBus {
    #[zbus(name = "NameHasOwner")]
    async fn name_has_owner(&self, name: &str) -> bool {
        assert_eq!(name, KWIN);
        self.queries.fetch_add(1, Ordering::SeqCst);
        self.kwin_owned.load(Ordering::SeqCst)
    }

    #[zbus(signal)]
    async fn name_owner_changed(
        emitter: &SignalEmitter<'_>,
        name: &str,
        old_owner: &str,
        new_owner: &str,
    ) -> zbus::Result<()>;
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test]
async fn a_kwin_script_is_installed_again_each_time_kwin_arrives() {
    let kwin_owned = Arc::new(AtomicBool::new(false));
    let queries = Arc::new(AtomicUsize::new(0));
    let (server_socket, client_socket) = UnixStream::pair().unwrap();
    // zbus 6.6 deprecated its helpers for writing a bus. This mock needs one:
    // signals only count as the bus's own when they carry the bus's name.
    #[allow(deprecated)]
    let server = Builder::unix_stream(server_socket)
        .server(zbus::Guid::generate())
        .p2p()
        .unique_name("org.freedesktop.DBus")
        .serve_at(BUS_PATH, SessionBus { kwin_owned: kwin_owned.clone(), queries: queries.clone() })
        .build();
    let client = Builder::unix_stream(client_socket).p2p().build();
    let (server, client) = tokio::try_join!(server, client).unwrap();
    let bus = server
        .object_server()
        .interface::<_, SessionBus>(BUS_PATH)
        .await
        .unwrap();
    let owner_changes_to = |owned: bool, old: &'static str, new: &'static str| {
        kwin_owned.store(owned, Ordering::SeqCst);
        SessionBus::name_owner_changed(bus.signal_emitter(), KWIN, old, new)
    };

    let availability = KWinAvailability::new();
    let watcher = tokio::spawn(run_kwin_watcher(client, availability.clone()));

    // Stands in for dbus-send against org.kde.KWin: it only works while KWin
    // owns its name.
    let attempts = Arc::new(AtomicUsize::new(0));
    let installer = tokio::spawn(keep_kwin_script_installed(
        availability.clone(),
        {
            let (attempts, kwin_owned) = (attempts.clone(), kwin_owned.clone());
            move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                kwin_owned.load(Ordering::SeqCst)
            }
        },
        |_| {},
    ));
    let attempted = |n: usize| {
        let attempts = attempts.clone();
        move || attempts.load(Ordering::SeqCst) >= n
    };
    // Each step waits for the watcher to have asked the bus, so the count of
    // arrivals, and with it the count of attempts, is exact.
    let asked = |n: usize| {
        let queries = queries.clone();
        move || queries.load(Ordering::SeqCst) >= n
    };

    // Cold boot: the daemon is up before KWin, so the first attempt fails.
    wait_for("the watcher's first query", asked(1)).await;
    wait_for("the first attempt", attempted(1)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // KWin arrives: the script goes in.
    owner_changes_to(true, "", ":1.50").await.unwrap();
    wait_for("an install after KWin arrived", attempted(2)).await;

    // KWin leaves: nothing to install into.
    owner_changes_to(false, ":1.50", "").await.unwrap();
    wait_for("the watcher to see KWin leave", || !availability.is_owned()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "no install while KWin is away");

    // KWin is back (a restart): the new one has no script of ours.
    owner_changes_to(true, "", ":1.51").await.unwrap();
    wait_for("an install after KWin came back", attempted(3)).await;
    wait_for("the watcher's query for that return", asked(4)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 3, "one install per arrival");

    installer.abort();
    watcher.abort();
}

/// KWin can arrive while an install is still running (it shells out and
/// waits for replies): that arrival must get an attempt of its own.
#[tokio::test]
async fn an_arrival_during_a_running_install_is_not_lost() {
    let availability = KWinAvailability::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let finished = Arc::new(std::sync::Mutex::new(finished));
    let installer = tokio::spawn(keep_kwin_script_installed(
        availability.clone(),
        {
            let attempts = attempts.clone();
            move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                finished.lock().unwrap().recv().is_ok()
            }
        },
        |_| {},
    ));
    let attempted = |n: usize| {
        let attempts = attempts.clone();
        move || attempts.load(Ordering::SeqCst) >= n
    };

    wait_for("the first attempt to start", attempted(1)).await;
    availability.set_owned(true);
    finish.send(()).unwrap();
    wait_for("an attempt for the arrival", attempted(2)).await;
    finish.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "one attempt per arrival");

    installer.abort();
}

/// The daemon keeps two scripts installed; one arrival reaches both.
#[tokio::test]
async fn every_installer_sees_the_same_arrival() {
    let availability = KWinAvailability::new();
    let counts = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let installers: Vec<_> = counts
        .iter()
        .map(|count| {
            let count = count.clone();
            tokio::spawn(keep_kwin_script_installed(
                availability.clone(),
                move || count.fetch_add(1, Ordering::SeqCst) > 0,
                |_| {},
            ))
        })
        .collect();
    let both = |n: usize| {
        let counts = counts.clone();
        move || counts.iter().all(|c| c.load(Ordering::SeqCst) >= n)
    };

    wait_for("both first attempts", both(1)).await;
    availability.set_owned(true);
    wait_for("both installs after the arrival", both(2)).await;

    for installer in installers {
        installer.abort();
    }
}

/// KWin numbers a script by the length of its list. A script loaded while
/// another of ours sits between its unload and its load is handed that one's
/// id; once the other is unloaded, the first one's `Script<id>.run` call finds
/// nothing and the install is reported as failed although KWin runs the
/// script. So the installs for one KWin run one at a time.
#[tokio::test]
async fn two_kwin_scripts_are_not_installed_at_the_same_time() {
    let availability = KWinAvailability::new();
    let running = Arc::new(AtomicUsize::new(0));
    let overlaps = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let install = {
        let (running, overlaps, finished) = (running.clone(), overlaps.clone(), finished.clone());
        move || {
            if running.fetch_add(1, Ordering::SeqCst) > 0 {
                overlaps.fetch_add(1, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(20));
            running.fetch_sub(1, Ordering::SeqCst);
            finished.fetch_add(1, Ordering::SeqCst);
            true
        }
    };
    let installers = [
        tokio::spawn(keep_kwin_script_installed(availability.clone(), install.clone(), |_| {})),
        tokio::spawn(keep_kwin_script_installed(availability.clone(), install, |_| {})),
    ];
    let installs = |n: usize| {
        let finished = finished.clone();
        move || finished.load(Ordering::SeqCst) >= n
    };

    wait_for("the first install of both scripts", installs(2)).await;
    // An arrival sends both installers round again, as at every daemon start.
    availability.set_owned(true);
    wait_for("the second install of both scripts", installs(4)).await;
    assert_eq!(overlaps.load(Ordering::SeqCst), 0, "two installs ran at the same time");

    for installer in installers {
        installer.abort();
    }
}
