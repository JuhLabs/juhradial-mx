use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use juhradiald::compositor::{run_kwin_watcher, KWinAvailability};
use zbus::{connection::Builder, interface, object_server::SignalEmitter};

struct LoginBus {
    kwin_owned: AtomicBool,
}

#[interface(name = "org.freedesktop.DBus")]
impl LoginBus {
    #[zbus(name = "NameHasOwner")]
    async fn name_has_owner(
        &self,
        name: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> bool {
        assert_eq!(name, "org.kde.KWin");
        let snapshot = self.kwin_owned.swap(true, Ordering::SeqCst);
        if !snapshot {
            // KWin registers after the bus took the snapshot, but before the
            // watcher consumes the reply. There will be no second signal.
            Self::name_owner_changed(&emitter, name, "", ":1.42")
                .await
                .unwrap();
        }
        snapshot
    }

    #[zbus(signal)]
    async fn name_owner_changed(
        emitter: &SignalEmitter<'_>,
        name: &str,
        old_owner: &str,
        new_owner: &str,
    ) -> zbus::Result<()>;
}

#[tokio::test]
async fn kwin_appearing_during_initial_query_is_detected() {
    let (server_socket, client_socket) = UnixStream::pair().unwrap();
    // zbus 6.6 deprecated its helpers for writing a bus. This mock needs one:
    // signals only count as the bus's own when they carry the bus's name.
    #[allow(deprecated)]
    let server = Builder::unix_stream(server_socket)
        .server(zbus::Guid::generate())
        .p2p()
        .unique_name("org.freedesktop.DBus")
        .serve_at(
            "/org/freedesktop/DBus",
            LoginBus {
                kwin_owned: AtomicBool::new(false),
            },
        )
        .build();
    let client = Builder::unix_stream(client_socket).p2p().build();
    let (_server, client) = tokio::try_join!(server, client).unwrap();

    let availability = KWinAvailability::new();
    let watcher = tokio::spawn(run_kwin_watcher(client, availability.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !availability.is_owned() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("watcher missed KWin taking ownership during startup");
    watcher.abort();
}
