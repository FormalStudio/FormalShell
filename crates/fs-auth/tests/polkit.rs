//! The polkit agent against a fake authority on a private bus.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use fs_auth::polkit::Agent;
use zbus::Connection;
use zbus::connection::Builder;
use zbus::zvariant::OwnedValue;

struct Daemon(Child, String);

impl Daemon {
    fn start() -> Daemon {
        // Not `--session`: that reads a config path baked into the package,
        // which a sandboxed build may not have.
        let dir = std::env::temp_dir();
        let conf = dir.join(format!("fs-auth-bus-{}.conf", std::process::id()));
        std::fs::write(
            &conf,
            format!(
                "<busconfig><type>session</type><listen>unix:tmpdir={}</listen><auth>EXTERNAL</auth>\
                 <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
                 <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
                dir.display()
            ),
        )
        .unwrap();
        let mut child = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&conf)
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon on PATH");
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
        let _ = std::fs::remove_file(&conf);
        assert!(address.starts_with("unix:"), "dbus-daemon printed {address:?}");
        Daemon(child, address.trim().to_owned())
    }

    async fn conn(&self) -> Connection {
        Builder::address(self.1.as_str()).unwrap().build().await.unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct Authority {
    calls: Arc<Mutex<Vec<(&'static str, String)>>>,
}

type Subject = (String, HashMap<String, OwnedValue>);

#[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Authority {
    fn register_authentication_agent(&self, _subject: Subject, _locale: String, path: String) {
        self.calls.lock().unwrap().push(("register", path));
    }

    fn unregister_authentication_agent(&self, _subject: Subject, path: String) {
        self.calls.lock().unwrap().push(("unregister", path));
    }
}

#[test]
fn the_callers_agent_path_is_what_polkitd_is_given() {
    const PATH: &str = "/org/example/shell/PolkitAgent";
    async_io::block_on(async {
        let daemon = Daemon::start();
        let authority = Authority::default();
        let calls = authority.calls.clone();
        let polkitd = daemon.conn().await;
        polkitd.object_server().at("/org/freedesktop/PolicyKit1/Authority", authority).await.unwrap();
        polkitd.request_name("org.freedesktop.PolicyKit1").await.unwrap();

        let conn = daemon.conn().await;
        let agent = Agent::register(&conn, "c1", PATH).await.unwrap();
        let xml = polkitd
            .call_method(conn.unique_name(), PATH, Some("org.freedesktop.DBus.Introspectable"), "Introspect", &())
            .await
            .unwrap();
        let xml: String = xml.body().deserialize().unwrap();
        assert!(xml.contains("org.freedesktop.PolicyKit1.AuthenticationAgent"), "{xml}");
        agent.unregister().await.unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![("register", PATH.to_owned()), ("unregister", PATH.to_owned())]);
    });
}
