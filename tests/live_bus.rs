//! Live test against a real accessibility bus. Run only through
//! `scripts/integration-test.sh`, which provides a private dbus-run-session,
//! Xvfb and an in-memory GSettings backend. Plain `cargo test` skips it.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use cu_atspi::{
    Action, ActionRequest, Coords, Delivery, Element, Expect, FindRequest, FindResult, Outcome,
    Reason, WindowHint, blocking,
};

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

    identity_expect_window_ref(&fixture, &hint, &result);
    deadline_skeleton_root(&hint, &result);
    ensure_scroll_set_value(&fixture, &hint);
    labelled_by_redaction(&fixture, &hint);
    wait_for_late_button();
    detached_widget(&fixture, &hint);

    // Stale after the app quits.
    let stale_ref = button.element_ref.clone();
    drop(fixture);
    std::thread::sleep(Duration::from_millis(300));
    let stale = blocking::action(&stale_ref, &Action::Click, &scope).unwrap();
    assert_eq!(stale.reason(), Some(Reason::StaleElement));
    let Outcome::Unavailable(u) = stale else {
        unreachable!()
    };
    assert_eq!(
        u.delivery,
        Some(Delivery::NotSent),
        "checked before sending"
    );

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

fn by_name<'a>(r: &'a FindResult, name: &str) -> &'a Element {
    r.elements
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} not listed"))
}

fn expect_of(e: &Element) -> Expect {
    Expect {
        role: e.role.clone(),
        name: e.name.clone(),
        accessible_id: e.accessible_id.clone(),
    }
}

fn act(
    e: &Element,
    scope: &str,
    action: Action,
    expect: Option<Expect>,
) -> Outcome<cu_atspi::ActionResult> {
    blocking::act(&ActionRequest {
        element_ref: e.element_ref.clone(),
        scope: scope.into(),
        action,
        expect,
        x11: true,
    })
    .expect("act")
}

/// find.identity, action.expect, delivery, find.window_ref.
fn identity_expect_window_ref(fixture: &Fixture, hint: &WindowHint, result: &FindResult) {
    // Identity fields on every element.
    let indices: Vec<u32> = result.elements.iter().map(|e| e.index).collect();
    for e in &result.elements {
        assert!(e.depth >= 1, "{e:?}");
        assert_eq!(e.path.len(), e.depth as usize, "{e:?}");
        if let Some(p) = e.parent_index {
            assert!(p < e.index && indices.contains(&p), "{e:?}");
        }
        assert!(e.unique.is_some(), "whole-window walk: {e:?}");
    }
    let press = by_name(result, "Press me");
    assert_eq!(press.unique, Some(true));
    if let Some(id) = press.accessible_id.as_deref() {
        assert_eq!(id, "press-me");
    }
    let twins: Vec<&Element> = result
        .elements
        .iter()
        .filter(|e| e.name == "Twin")
        .collect();
    assert_eq!(twins.len(), 2);
    assert!(twins.iter().all(|t| t.unique == Some(false)));
    // Truncated walks never claim uniqueness.
    let tiny = find(&FindRequest {
        window: hint.clone(),
        max_nodes: Some(4),
        ..Default::default()
    });
    assert!(tiny.truncated);
    assert!(tiny.elements.iter().all(|e| e.unique.is_none()));

    // --expect-json: a match acts and reports delivery; a mismatch sends nothing.
    let scope = result.scope.as_str();
    let ok = act(press, scope, Action::Click, Some(expect_of(press)))
        .ok()
        .expect("click with expect");
    assert_eq!(ok.ok, Some(true));
    assert_eq!(ok.delivery, Delivery::Sent);
    fixture.expect("CLICKED", Duration::from_secs(5));
    for wrong in [
        Expect {
            name: "Press you".into(),
            ..expect_of(press)
        },
        Expect {
            role: "check box".into(),
            ..expect_of(press)
        },
        Expect {
            accessible_id: Some("other-id".into()),
            ..expect_of(press)
        },
    ] {
        let Outcome::Unavailable(u) = act(press, scope, Action::Click, Some(wrong)) else {
            panic!("mismatch must not act")
        };
        assert_eq!(u.unavailable, Reason::ElementChanged);
        assert_eq!(u.delivery, Some(Delivery::NotSent));
    }
    // The twin's ref, the other twin's expectation: same role/name/id, so it
    // matches (expect is not identity proof; `unique` is).
    let crossed = act(twins[0], scope, Action::Focus, Some(expect_of(twins[1])));
    assert!(crossed.ok().is_some());
    // Without --expect-json the result still carries delivery.
    let plain = act(press, scope, Action::Focus, None).ok().unwrap();
    assert_eq!(plain.delivery, Delivery::Sent);
    let Outcome::Unavailable(u) = act(press, "v1|:1.1|/x|1", Action::Click, None) else {
        panic!()
    };
    assert_eq!(u.delivery, Some(Delivery::NotSent));

    // --window-ref: used when it is a showing toplevel of the matched app.
    let with_ref = find(&FindRequest {
        window: hint.clone(),
        window_ref: Some(result.window.element_ref.clone()),
        ..Default::default()
    });
    assert_eq!(with_ref.window_ref_used, Some(true));
    assert_eq!(with_ref.window.element_ref, result.window.element_ref);
    assert_eq!(with_ref.scope, result.scope);
    for bogus in [
        "garbage".to_string(),
        by_name(result, "Press me").element_ref.clone(),
        format!(
            "{}/org/a11y/atspi/accessible/987654",
            result.scope.split('|').nth(1).unwrap()
        ),
    ] {
        let r = find(&FindRequest {
            window: hint.clone(),
            window_ref: Some(bogus.clone()),
            ..Default::default()
        });
        assert_eq!(r.window_ref_used, Some(false), "{bogus}");
        assert_eq!(r.window.element_ref, result.window.element_ref);
    }
    assert_eq!(
        find(&FindRequest {
            window: hint.clone(),
            ..Default::default()
        })
        .window_ref_used,
        None
    );
    // Title change: the window ref still names the window.
    let rename = by_name(result, "Rename window");
    act(rename, scope, Action::Click, Some(expect_of(rename)))
        .ok()
        .unwrap();
    fixture.expect("RENAMED", Duration::from_secs(5));
    let renamed = find(&FindRequest {
        window: hint.clone(),
        window_ref: Some(result.window.element_ref.clone()),
        ..Default::default()
    });
    assert_eq!(renamed.window_ref_used, Some(true));
    assert_eq!(renamed.window.title, "cu-atspi fixture (renamed)");
    assert_eq!(renamed.scope, result.scope);
    // No hint rect: X11 SCREEN coordinates stay global.
    assert_eq!(renamed.coords, Coords::Screen);
    // A hint rect of the listed title, which the ref window no longer
    // carries and whose extents differ: no screen geometry from it.
    let elsewhere = find(&FindRequest {
        window: WindowHint {
            rect_screen_logical: Some(cu_atspi::Rect::new(3000, 3000, 50, 40)),
            ..hint.clone()
        },
        window_ref: Some(result.window.element_ref.clone()),
        ..Default::default()
    });
    assert_eq!(elsewhere.window_ref_used, Some(true));
    assert_eq!(elsewhere.coords, Coords::WindowOnly);
    assert_eq!(elsewhere.window.rect_screen, None);
    assert!(elsewhere.elements.iter().all(|e| e.rect_screen.is_none()));
}

/// find.skeleton and find.root.
fn deadline_skeleton_root(hint: &WindowHint, result: &FindResult) {
    let skeleton = find(&FindRequest {
        window: hint.clone(),
        skeleton: true,
        ..Default::default()
    });
    assert!(!skeleton.elements.is_empty());
    assert!(
        skeleton.elements.iter().all(|e| e.child_count >= Some(1)),
        "containers only"
    );
    assert!(result.elements.iter().all(|e| e.child_count.is_none()));
    // The box that holds the buttons: the container whose subtree has "Press me".
    let press = by_name(result, "Press me");
    let container = skeleton
        .elements
        .iter()
        .filter(|e| press.path.starts_with(&e.path) && e.path.len() < press.path.len())
        .max_by_key(|e| e.depth)
        .expect("a listed container above the button");

    let rooted = find(&FindRequest {
        window: hint.clone(),
        root_ref: Some(container.element_ref.clone()),
        root_scope: Some(result.scope.clone()),
        ..Default::default()
    });
    assert_eq!(
        rooted.root_ref.as_deref(),
        Some(container.element_ref.as_str())
    );
    assert_eq!(rooted.scope, result.scope);
    assert_eq!(rooted.window.element_ref, result.window.element_ref);
    assert!(rooted.elements.iter().all(|e| e.unique.is_none()));
    let inner = by_name(&rooted, "Press me");
    assert_eq!(inner.element_ref, press.element_ref);
    assert_eq!(
        inner.depth as usize,
        press.depth as usize - container.depth as usize
    );
    assert!(
        !rooted
            .elements
            .iter()
            .any(|e| e.element_ref == container.element_ref),
        "the root is never listed"
    );
    // Combined with --skeleton and --max-depth.
    let rooted_skeleton = find(&FindRequest {
        window: hint.clone(),
        root_ref: Some(result.window.element_ref.clone()),
        root_scope: Some(result.scope.clone()),
        skeleton: true,
        max_depth: Some(1),
        ..Default::default()
    });
    assert!(rooted_skeleton.elements.iter().all(|e| e.depth == 1));

    // Another window path in the scope: out_of_scope. A gone element: stale.
    let parts: Vec<&str> = result.scope.split('|').collect();
    let other_window = format!(
        "v1|{}|/org/a11y/atspi/accessible/9999|{}",
        parts[1], parts[3]
    );
    let r = blocking::find(&FindRequest {
        window: hint.clone(),
        root_ref: Some(container.element_ref.clone()),
        root_scope: Some(other_window),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.reason(), Some(Reason::OutOfScope));
    let r = blocking::find(&FindRequest {
        window: hint.clone(),
        root_ref: Some(format!("{}/org/a11y/atspi/accessible/987654", parts[1])),
        root_scope: Some(result.scope.clone()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.reason(), Some(Reason::StaleElement));

    // --deadline-ms: a short find still answers (maybe truncated: deadline).
    let started = Instant::now();
    let quick = find(&FindRequest {
        window: hint.clone(),
        deadline_ms: Some(100),
        ..Default::default()
    });
    assert!(started.elapsed() < Duration::from_millis(2100 + 500));
    if quick.truncated {
        assert!(quick.elements.iter().all(|e| e.unique.is_none()));
    }
}

fn ok_result(o: Outcome<cu_atspi::ActionResult>) -> cu_atspi::ActionResult {
    match o {
        Outcome::Ok(r) => r,
        Outcome::Unavailable(u) => panic!("unavailable: {u:?}"),
    }
}

fn refused(o: Outcome<cu_atspi::ActionResult>) -> (Reason, cu_atspi::Unavailable) {
    match o {
        Outcome::Unavailable(u) => (u.unavailable, u),
        Outcome::Ok(r) => panic!("expected unavailable, got {r:?}"),
    }
}

/// action.ensure, action.scroll_to, action.set_value.
fn ensure_scroll_set_value(fixture: &Fixture, hint: &WindowHint) {
    use cu_atspi::plan::Goal;
    let r = find(&FindRequest {
        window: hint.clone(),
        ..Default::default()
    });
    let scope = r.scope.as_str();
    let ensure = |e: &Element, goal: Goal| act(e, scope, Action::Ensure(goal), Some(expect_of(e)));

    // Check box: sent once, then already there.
    let agree = by_name(&r, "Agree");
    let on = ok_result(ensure(agree, Goal::Checked));
    assert_eq!(
        (on.ok, on.already, on.delivery),
        (Some(true), Some(false), Delivery::Sent),
        "{on:?}"
    );
    assert_eq!(on.action, "ensure_checked");
    assert!(on.method.starts_with("action:"), "{on:?}");
    assert_eq!(on.post.as_ref().and_then(|p| p.checked), Some(true));
    fixture.expect("AGREE:True", Duration::from_secs(5));
    let again = ok_result(ensure(agree, Goal::Checked));
    assert_eq!(
        (
            again.ok,
            again.already,
            again.delivery,
            again.method.as_str()
        ),
        (Some(true), Some(true), Delivery::NotSent, "none")
    );
    let off = ok_result(ensure(agree, Goal::Unchecked));
    assert_eq!((off.ok, off.delivery), (Some(true), Delivery::Sent));
    assert_eq!(off.post.as_ref().and_then(|p| p.checked), Some(false));
    fixture.expect("AGREE:False", Duration::from_secs(5));

    // Expander.
    let more = by_name(&r, "More options");
    let open = ok_result(ensure(more, Goal::Expanded));
    assert_eq!(
        (open.ok, open.delivery),
        (Some(true), Delivery::Sent),
        "{open:?}"
    );
    assert_eq!(open.post.as_ref().and_then(|p| p.expanded), Some(true));
    fixture.expect("EXPANDED:True", Duration::from_secs(5));
    assert_eq!(ok_result(ensure(more, Goal::Expanded)).already, Some(true));
    let shut = ok_result(ensure(more, Goal::Collapsed));
    assert_eq!(
        (shut.ok, shut.delivery),
        (Some(true), Delivery::Sent),
        "{shut:?}"
    );
    assert_eq!(shut.post.as_ref().and_then(|p| p.expanded), Some(false));
    fixture.expect("EXPANDED:False", Duration::from_secs(5));

    // List row: Selection.SelectChild on the list.
    let row_b = by_name(&r, "Row B");
    let picked = ok_result(ensure(row_b, Goal::Selected));
    assert_eq!(
        (picked.ok, picked.delivery),
        (Some(true), Delivery::Sent),
        "{picked:?}"
    );
    assert_eq!(picked.post.as_ref().and_then(|p| p.selected), Some(true));
    eprintln!("ensure-selected method: {}", picked.method);
    fixture.expect("SELECTED:Row B", Duration::from_secs(5));
    assert_eq!(ok_result(ensure(row_b, Goal::Selected)).already, Some(true));

    // Planner refusals send nothing.
    let press = by_name(&r, "Press me");
    for goal in [Goal::Checked, Goal::Expanded, Goal::Selected] {
        let (reason, u) = refused(ensure(press, goal));
        assert_eq!(reason, Reason::UnsupportedAction, "{goal:?}");
        assert_eq!(u.delivery, Some(Delivery::NotSent));
    }

    // Slider: set-value, read back, range refusal.
    let volume = by_name(&r, "Volume");
    assert_eq!(volume.value.as_deref(), Some("10"));
    let set = ok_result(act(
        volume,
        scope,
        Action::SetValue(42.0),
        Some(expect_of(volume)),
    ));
    assert_eq!(
        (
            set.ok,
            set.delivery,
            set.method.as_str(),
            set.action.as_str()
        ),
        (Some(true), Delivery::Sent, "set_current_value", "set_value"),
        "{set:?}"
    );
    assert_eq!(
        set.post.as_ref().and_then(|p| p.value.as_deref()),
        Some("42")
    );
    assert_eq!(set.already, None);
    fixture.expect("VALUE:42", Duration::from_secs(5));
    let (reason, u) = refused(act(
        volume,
        scope,
        Action::SetValue(1000.0),
        Some(expect_of(volume)),
    ));
    assert_eq!(reason, Reason::ValueOutOfRange);
    assert_eq!(u.delivery, Some(Delivery::NotSent));
    let range = u.range.expect("range");
    assert_eq!((range.min, range.max), (0.0, 100.0));
    let (reason, _) = refused(act(
        press,
        scope,
        Action::SetValue(1.0),
        Some(expect_of(press)),
    ));
    assert_eq!(reason, Reason::UnsupportedAction);

    // scroll-to: always sent; GTK 3 may answer false (no ScrollTo support).
    let hidden = find(&FindRequest {
        window: hint.clone(),
        include_hidden: true,
        title_contains: Some("Bottom row".into()),
        ..Default::default()
    });
    let bottom = by_name(&hidden, "Bottom row");
    let scrolled = ok_result(act(
        bottom,
        scope,
        Action::ScrollTo,
        Some(expect_of(bottom)),
    ));
    assert_eq!(scrolled.action, "scroll_to");
    assert_eq!(scrolled.method, "scroll_to");
    assert_eq!(scrolled.delivery, Delivery::Sent, "{scrolled:?}");
    assert!(scrolled.ok.is_some());
    eprintln!("scroll-to answered ok={:?}", scrolled.ok);

    // The combo box is listed; ensure-* on it is planned, not asserted here
    // (an open GTK popup would grab the X server for the rest of the test).
    assert!(r.elements.iter().any(|e| e.role == "combo box"));
}

fn by_id<'a>(r: &'a FindResult, id: &str) -> &'a Element {
    r.elements
        .iter()
        .find(|e| e.accessible_id.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("accessible id {id} not listed (needs ATK >= 2.34)"))
}

fn value_of(e: &Element) -> (Option<String>, bool) {
    (e.value.clone(), e.value_redacted)
}

fn post_of(r: &cu_atspi::ActionResult) -> (Option<String>, bool) {
    let post = r.post.as_ref().expect("post state");
    (post.value.clone(), post.value_redacted)
}

const WITHHELD: (Option<String>, bool) = (None, true);

/// find.redaction through `labelled-by`: a field whose accessible name is
/// empty and whose mnemonic label looks secret is withheld exactly like a
/// field with that label as its own name, in a whole-window walk, a rooted
/// walk, `ax-action` post states and set-text; its anchored child inherits
/// the taint. A field with a plain label stays readable.
fn labelled_by_redaction(fixture: &Fixture, hint: &WindowHint) {
    let r = find(&FindRequest {
        window: hint.clone(),
        ..Default::default()
    });
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("must-not-leak"), "{json}");

    // No name, no description, a plain text role: only the relation can
    // make it a secret.
    let code = by_id(&r, "code");
    assert_eq!(
        (
            code.role.as_str(),
            code.name.as_str(),
            code.description.as_str()
        ),
        ("text", "", ""),
        "{code:?}"
    );
    assert_eq!(value_of(code), WITHHELD, "{code:?}");
    let named = by_id(&r, "named-code");
    assert_eq!(named.name, "Security code");
    assert_eq!(value_of(named), WITHHELD, "{named:?}");
    let city = by_id(&r, "city");
    assert_eq!((city.name.as_str(), city.role.as_str()), ("", "text"));
    assert_eq!(value_of(city), (Some("Springfield".into()), false));
    let recovery = by_id(&r, "recovery");
    assert_eq!(recovery.name, "");
    assert_eq!(value_of(recovery), WITHHELD, "{recovery:?}");
    // The entry anchored in the labelled text view inherits its taint.
    let note = by_id(&r, "note");
    assert_eq!(note.name, "Note");
    assert_eq!(value_of(note), WITHHELD, "{note:?}");

    // --root-ref at the labelled text view: its child is still withheld.
    let rooted = |root: &Element| {
        let out = find(&FindRequest {
            window: hint.clone(),
            root_ref: Some(root.element_ref.clone()),
            root_scope: Some(r.scope.clone()),
            ..Default::default()
        });
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("must-not-leak"), "{json}");
        out
    };
    assert_eq!(value_of(by_id(&rooted(recovery), "note")), WITHHELD);
    // --root-ref under it (the anchored entry): nothing listed, nothing leaks.
    assert!(rooted(note).elements.is_empty());
    // --root-ref at the column that holds the fields: the whole-window answers.
    let skeleton = find(&FindRequest {
        window: hint.clone(),
        skeleton: true,
        ..Default::default()
    });
    let column = skeleton
        .elements
        .iter()
        .filter(|e| code.path.starts_with(&e.path) && e.path.len() < code.path.len())
        .max_by_key(|e| e.depth)
        .expect("a listed container above the fields");
    let in_column = rooted(column);
    for id in ["code", "city", "named-code", "recovery", "note"] {
        assert_eq!(
            value_of(by_id(&in_column, id)),
            value_of(by_id(&r, id)),
            "{id}"
        );
    }

    // ax-action: the post state of the labelled field is withheld like the
    // named one's, and set-text treats both as secrets.
    let scope = r.scope.as_str();
    let focus = |e: &Element| ok_result(act(e, scope, Action::Focus, Some(expect_of(e))));
    assert_eq!(post_of(&focus(code)), WITHHELD);
    assert_eq!(post_of(&focus(named)), WITHHELD);
    assert_eq!(post_of(&focus(note)), WITHHELD, "ancestor chain");
    assert_eq!(post_of(&focus(city)), (Some("Springfield".into()), false));
    let set = |e: &Element, text: &str| {
        let out = ok_result(act(
            e,
            scope,
            Action::SetText(text.into()),
            Some(expect_of(e)),
        ));
        assert_eq!(out.ok, Some(true), "{out:?}");
        out
    };
    let set_code = set(code, "1111");
    fixture.expect("CODE:1111", Duration::from_secs(5));
    let set_named = set(named, "2222");
    fixture.expect("NAMED_CODE:2222", Duration::from_secs(5));
    let set_note = set(note, "3333");
    fixture.expect("NOTE:3333", Duration::from_secs(5));
    for out in [&set_code, &set_named, &set_note] {
        assert_eq!(post_of(out), WITHHELD, "{out:?}");
    }
    assert_eq!(set_code.method, set_named.method);
    let set_city = set(city, "Shelbyville");
    fixture.expect("CITY:Shelbyville", Duration::from_secs(5));
    assert_eq!(post_of(&set_city), (Some("Shelbyville".into()), false));
}

/// A destroyed widget whose accessible stays on the bus with a null Parent
/// (GTK 3) is gone: stale_element, nothing sent; its replacement is listed
/// under a new ref with the same accessible id.
fn detached_widget(fixture: &Fixture, hint: &WindowHint) {
    let r = find(&FindRequest {
        window: hint.clone(),
        ..Default::default()
    });
    let old = by_name(&r, "Press me").clone();
    let swap = by_name(&r, "Swap the first button");
    let swapped = ok_result(act(swap, &r.scope, Action::Click, Some(expect_of(swap))));
    assert_eq!(swapped.ok, Some(true), "{swapped:?}");
    fixture.expect("REPLACED", Duration::from_secs(5));

    let (reason, u) = refused(act(&old, &r.scope, Action::Click, Some(expect_of(&old))));
    assert_eq!(reason, Reason::StaleElement, "{u:?}");
    assert_eq!(
        u.delivery,
        Some(Delivery::NotSent),
        "checked before sending"
    );
    let rooted = blocking::find(&FindRequest {
        window: hint.clone(),
        root_ref: Some(old.element_ref.clone()),
        root_scope: Some(r.scope.clone()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(rooted.reason(), Some(Reason::StaleElement));

    let again = find(&FindRequest {
        window: hint.clone(),
        ..Default::default()
    });
    let new = by_name(&again, "Press me");
    assert_ne!(new.element_ref, old.element_ref);
    assert_eq!(new.accessible_id, old.accessible_id);
    let clicked = ok_result(act(new, &again.scope, Action::Click, Some(expect_of(new))));
    assert_eq!(clicked.ok, Some(true), "{clicked:?}");
    fixture.expect("CLICKED", Duration::from_secs(5));
}

/// A fresh fixture: poll with --deadline-ms until the late button shows up.
fn wait_for_late_button() {
    let fixture = Fixture::start();
    let hint = WindowHint {
        pid: Some(fixture.pid()),
        title: Some("cu-atspi fixture".into()),
        x11: true,
        ..Default::default()
    };
    let end = Instant::now() + Duration::from_secs(10);
    let mut absent = 0;
    loop {
        let started = Instant::now();
        let r = blocking::find(&FindRequest {
            window: hint.clone(),
            title_contains: Some("Late".into()),
            deadline_ms: Some(300),
            ..Default::default()
        })
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(2300 + 500),
            "{:?}",
            started.elapsed()
        );
        if let Outcome::Ok(r) = r
            && r.elements.iter().any(|e| e.name == "Late button")
        {
            break;
        }
        absent += 1;
        assert!(Instant::now() < end, "late button never appeared");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(absent >= 1, "the button appears 1 s after READY");
    fixture.expect("LATE", Duration::from_secs(1));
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
