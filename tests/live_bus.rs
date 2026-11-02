//! Live test against a real accessibility bus. Run only through
//! `scripts/integration-test.sh`, which provides a private dbus-run-session,
//! Xvfb and an in-memory GSettings backend. Plain `cargo test` skips it.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use cu_atspi::{Action, Coords, FindRequest, Outcome, Reason, WindowHint, blocking};

struct Fixture {
    child: Child,
    lines: Receiver<String>,
}

impl Fixture {
    fn start() -> Fixture {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gtk_window.py");
        let mut child = Command::new("python3")
            .arg(script)
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn GTK fixture");
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let fixture = Fixture { child, lines };
        fixture.expect("READY", Duration::from_secs(20));
        fixture
    }

    fn expect(&self, wanted: &str, within: Duration) {
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if line == wanted => return,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        panic!("fixture never printed {wanted:?}");
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn live() -> bool {
    let private = std::env::var("CU_ATSPI_PRIVATE_BUS").unwrap_or_default();
    let current = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    if std::env::var("CU_ATSPI_LIVE").as_deref() != Ok("1") || private.is_empty() {
        eprintln!("skipped: run scripts/integration-test.sh");
        return false;
    }
    assert_eq!(
        private, current,
        "refusing to run outside the private session bus"
    );
    true
}

fn find(req: &FindRequest) -> cu_atspi::FindResult {
    // Toolkits register asynchronously; give the tree a moment to appear.
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match blocking::find(req).expect("find") {
            Outcome::Ok(r) => return r,
            Outcome::Unavailable(u) if Instant::now() < end => {
                eprintln!("waiting: {:?}", u.unavailable);
                std::thread::sleep(Duration::from_millis(300));
            }
            Outcome::Unavailable(u) => panic!("find unavailable: {u:?}"),
        }
    }
}

#[test]
#[ignore = "needs a private a11y session: scripts/integration-test.sh"]
fn live_enable_find_act_restore() {
    if !live() {
        return;
    }

    let doctor = blocking::doctor();
    assert!(doctor.bus, "{doctor:?}");
    assert!(!doctor.screen_reader, "{doctor:?}");

    // Holder A = this test process; holder B = a second long-lived process.
    let me = std::process::id();
    let mut other = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn sleep");
    let enabled = blocking::enable(me)
        .expect("enable")
        .ok()
        .expect("bus available");
    assert!(!enabled.previous, "{enabled:?}");
    assert!(enabled.changed, "{enabled:?}");
    assert_eq!(enabled.holders, 1);
    assert!(blocking::doctor().is_enabled);

    // A second holder joins the lease without writing.
    let joined = blocking::enable(other.id()).unwrap().ok().unwrap();
    assert!(!joined.changed, "{joined:?}");
    assert_eq!(joined.reason.as_deref(), Some("joined"));
    assert_eq!(joined.holders, 2);
    assert!(blocking::enable(999_999_999).is_err(), "dead holder pid");

    let fixture = Fixture::start();
    let hint = WindowHint {
        pid: Some(fixture.pid()),
        title: Some("cu-atspi fixture".into()),
        x11: true,
        ..Default::default()
    };
    let result = find(&FindRequest {
        window: hint.clone(),
        ..Default::default()
    });
    let json = serde_json::to_string_pretty(&result).unwrap();
    eprintln!("{json}");
    assert!(
        !json.contains("hunter2"),
        "password text leaked into find output"
    );
    assert_eq!(result.coords, Coords::Screen);
    assert_eq!(result.window.title, "cu-atspi fixture");

    let button = result
        .elements
        .iter()
        .find(|e| e.name == "Press me")
        .expect("button found");
    assert_eq!(button.ax_role, "AXButton");
    assert_eq!(button.role, "push button");
    assert!(button.actions.iter().any(|a| a == "click"));
    assert!(button.rect_screen.is_some() && button.rect_window.is_some());

    let entry = result
        .elements
        .iter()
        .find(|e| e.name == "Name field")
        .expect("entry found");
    assert_eq!(entry.value.as_deref(), Some("initial"));

    let secret = result
        .elements
        .iter()
        .find(|e| e.role == "password text")
        .expect("password field found");
    assert!(
        secret.value.is_none() && secret.value_redacted,
        "{secret:?}"
    );

    // Labels are not interactive; a role filter brings them back.
    assert!(!result.elements.iter().any(|e| e.name == "Status: ready"));
    let labels = find(&FindRequest {
        window: hint.clone(),
        role: Some("AXStaticText".into()),
        ..Default::default()
    });
    assert!(labels.elements.iter().any(|e| e.name == "Status: ready"));
    assert!(labels.elements.iter().all(|e| e.ax_role == "AXStaticText"));

    let only_buttons = find(&FindRequest {
        window: hint.clone(),
        role: Some("push button".into()),
        title_contains: Some("press".into()),
        ..Default::default()
    });
    assert_eq!(only_buttons.elements.len(), 1);

    let tiny = find(&FindRequest {
        window: hint.clone(),
        max_nodes: Some(2),
        ..Default::default()
    });
    assert!(tiny.truncated);
    assert_eq!(
        tiny.truncated_reason,
        Some(cu_atspi::TruncatedReason::Nodes)
    );

    // Click through AT-SPI.
    let scope = result.scope.clone();
    assert_eq!(result.matched_by, cu_atspi::MatchedBy::Pid);
    let clicked = blocking::action(&button.element_ref, &Action::Click, &scope)
        .unwrap()
        .ok()
        .expect("click result");
    assert_eq!(clicked.ok, Some(true), "{clicked:?}");
    assert_eq!(clicked.method, "action:click");
    fixture.expect("CLICKED", Duration::from_secs(5));

    // Set text.
    let typed = blocking::action(&entry.element_ref, &Action::SetText("hello".into()), &scope)
        .unwrap()
        .ok()
        .expect("set_text result");
    assert_eq!(typed.ok, Some(true), "{typed:?}");
    fixture.expect("TEXT:hello", Duration::from_secs(5));
    assert_eq!(
        typed.post.as_ref().and_then(|p| p.value.as_deref()),
        Some("hello")
    );

    // Setting a password field works, but its value is never read back.
    let secret_set = blocking::action(&secret.element_ref, &Action::SetText("x".into()), &scope)
        .unwrap()
        .ok()
        .unwrap();
    let post = secret_set.post.unwrap();
    assert!(post.value.is_none() && post.value_redacted);

    let focused = blocking::action(&entry.element_ref, &Action::Focus, &scope)
        .unwrap()
        .ok()
        .unwrap();
    assert_eq!(focused.method, "grab_focus");

    // set_text on a button is refused.
    let refused =
        blocking::action(&button.element_ref, &Action::SetText("x".into()), &scope).unwrap();
    assert_eq!(refused.reason(), Some(Reason::NotEditable));

    // Scope: another window path, another bus, another pid.
    let parts: Vec<&str> = scope.split('|').collect();
    let other_window = format!(
        "v1|{}|/org/a11y/atspi/accessible/9999|{}",
        parts[1], parts[3]
    );
    let r = blocking::action(&button.element_ref, &Action::Click, &other_window).unwrap();
    assert_eq!(r.reason(), Some(Reason::OutOfScope));
    let other_bus = format!("v1|:1.9999|{}|{}", parts[2], parts[3]);
    let r = blocking::action(&button.element_ref, &Action::Click, &other_bus).unwrap();
    assert_eq!(r.reason(), Some(Reason::OutOfScope));
    let other_pid = format!("v1|{}|{}|1", parts[1], parts[2]);
    let r = blocking::action(&button.element_ref, &Action::Click, &other_pid).unwrap();
    assert_eq!(r.reason(), Some(Reason::StaleElement));
    // The window frame itself is inside its own scope.
    let r = blocking::action(&result.window.element_ref, &Action::Focus, &scope).unwrap();
    assert_ne!(r.reason(), Some(Reason::OutOfScope));

    // Stale after the app quits.
    let stale_ref = button.element_ref.clone();
    drop(fixture);
    std::thread::sleep(Duration::from_millis(300));
    let stale = blocking::action(&stale_ref, &Action::Click, &scope).unwrap();
    assert_eq!(stale.reason(), Some(Reason::StaleElement));

    // Lease: A leaves first, B still holds it.
    let left = blocking::restore(me).unwrap().ok().unwrap();
    assert!(!left.restored, "{left:?}");
    assert_eq!(left.reason.as_deref(), Some("other_holders"));
    assert_eq!(left.holders_left, 1);
    assert!(blocking::doctor().is_enabled);

    // B crashes without restoring: the next doctor heals it.
    other.kill().unwrap();
    other.wait().unwrap();
    let healed = blocking::doctor();
    assert!(healed.restored_stale_lease, "{healed:?}");
    assert!(!healed.is_enabled, "{healed:?}");
    assert_eq!(healed.lease_holders, Some(0));

    let nothing = blocking::restore(me).unwrap().ok().unwrap();
    assert!(!nothing.restored);
    assert_eq!(nothing.reason.as_deref(), Some("nothing_to_restore"));
    assert!(!blocking::doctor().is_enabled);
}

#[test]
#[ignore = "needs a private a11y session: scripts/integration-test.sh"]
fn live_app_not_found() {
    if !live() {
        return;
    }
    let r = blocking::find(&FindRequest {
        window: WindowHint {
            wm_class: Some("no-such-app-xyz".into()),
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.reason(), Some(Reason::AppNotFound));
}
