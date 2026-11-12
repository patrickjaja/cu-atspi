//! `cu-atspi`: AT-SPI accessibility elements for the claude-desktop-extra
//! Computer Use bridges (`ax-enable`, `ax-restore`, `ax-find`, `ax-action`,
//! and the `atspi` key of `doctor`).
//!
//! The async API needs a tokio runtime (any flavor). Bridges without tokio
//! use [`blocking`], which runs each call on its own thread with a
//! current-thread runtime, so it is safe to call from anywhere.
//!
//! Results serialize to the JSON the bridges print. Missing pieces are
//! [`Outcome::Unavailable`] (`{"unavailable": "<reason>", "hint": "..."}`,
//! exit 0); only unexpected runtime failures are `Err` (exit 1).

mod bus;
#[cfg(feature = "clap")]
pub mod cli;
mod edit;
pub mod frame;
pub mod guard;
pub mod identity;
mod lease;
mod ops;
pub mod plan;
mod request;
pub mod roles;
mod scope;
mod types;
pub mod walk;
pub mod window;

pub use ops::{act, action, doctor, enable, find, restore};
pub use request::{
    ActionKind, ActionRequest, FEATURES, RequestError, action_from_stdin, action_input, features,
    features_json, parse_expect_json,
};
pub use types::*;

/// Synchronous wrappers for bridges without a tokio runtime.
pub mod blocking {
    use crate::request::ActionRequest;
    use crate::types::*;

    fn run<T, F>(make: impl FnOnce() -> F + Send) -> Result<T>
    where
        F: std::future::Future<Output = T>,
        T: Send,
    {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| Error(format!("tokio runtime: {e}")))?;
                    Ok(rt.block_on(make()))
                })
                .join()
                .map_err(|_| Error("accessibility worker thread panicked".into()))?
        })
    }

    /// Never fails: a runtime or thread failure is reported in `error`.
    pub fn doctor() -> AtspiDoctor {
        run(crate::doctor).unwrap_or_else(|e| AtspiDoctor {
            error: Some(e.0),
            ..Default::default()
        })
    }

    pub fn enable(holder_pid: u32) -> Result<Outcome<EnableResult>> {
        run(move || crate::enable(holder_pid))?
    }

    pub fn restore(holder_pid: u32) -> Result<Outcome<RestoreResult>> {
        run(move || crate::restore(holder_pid))?
    }

    pub fn find(req: &FindRequest) -> Result<Outcome<FindResult>> {
        run(|| crate::find(req))?
    }

    pub fn action(
        element_ref: &str,
        action: &Action,
        scope: &str,
    ) -> Result<Outcome<ActionResult>> {
        run(|| crate::action(element_ref, action, scope))?
    }

    pub fn act(req: &ActionRequest) -> Result<Outcome<ActionResult>> {
        run(|| crate::act(req))?
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unavailable_shape() {
        let o: Outcome<FindResult> = Outcome::unavailable(Reason::NoAtspiBus, "h");
        assert_eq!(
            serde_json::to_value(&o).unwrap(),
            json!({"unavailable": "no_atspi_bus", "hint": "h"})
        );
        let o: Outcome<FindResult> = Outcome::Unavailable(
            Unavailable::new(Reason::AmbiguousWindow, "h").with_candidates(vec!["A".into()]),
        );
        assert_eq!(
            serde_json::to_value(&o).unwrap(),
            json!({"unavailable": "ambiguous_window", "hint": "h", "candidates": ["A"]})
        );
        for (r, s) in [
            (Reason::NoTreeExposed, "no_tree_exposed"),
            (Reason::StaleElement, "stale_element"),
            (Reason::ScreenReaderActive, "screen_reader_active"),
            (Reason::AppNotFound, "app_not_found"),
            (Reason::NoAction, "no_action"),
            (Reason::NotEditable, "not_editable"),
            (Reason::OutOfScope, "out_of_scope"),
            (Reason::ElementChanged, "element_changed"),
            (Reason::UnsupportedAction, "unsupported_action"),
            (Reason::RequiresInput, "requires_input"),
            (Reason::ValueOutOfRange, "value_out_of_range"),
        ] {
            assert_eq!(serde_json::to_value(r).unwrap(), json!(s));
            assert_eq!(r.as_str(), s);
        }
    }

    #[test]
    fn find_result_shape() {
        let r = FindResult {
            app: AppInfo {
                name: "mousepad".into(),
                pid: Some(4242),
                toolkit: Some("GTK".into()),
            },
            matched_by: MatchedBy::Pid,
            scope: "v1|:1.42|/org/a11y/atspi/accessible/1|4242".into(),
            window: WindowInfo {
                id: Some("0x3a00007".into()),
                title: "Untitled 1 - Mousepad".into(),
                element_ref: ":1.42/org/a11y/atspi/accessible/1".into(),
                rect_screen: Some(Rect::new(100, 50, 800, 600)),
                output: None,
                frame_class: FrameClass::X11Global,
            },
            coords: Coords::Screen,
            elements: vec![Element {
                index: 7,
                element_ref: ":1.42/org/a11y/atspi/accessible/17".into(),
                role: "push button".into(),
                ax_role: "AXButton".into(),
                name: "Save".into(),
                description: String::new(),
                states: vec![],
                actions: vec!["click".into()],
                value: None,
                value_redacted: false,
                rect_window: Some(Rect::new(10, 40, 80, 30)),
                rect_screen: Some(Rect::new(110, 90, 80, 30)),
                accessible_id: None,
                depth: 3,
                parent_index: Some(4),
                path: vec![0, 2, 1],
                unique: Some(true),
                child_count: None,
            }],
            truncated: false,
            truncated_reason: None,
            total_seen: 120,
            window_ref_used: None,
            root_ref: None,
        };
        let v = serde_json::to_value(Outcome::Ok(r)).unwrap();
        assert_eq!(v["coords"], "screen");
        assert_eq!(v["matched_by"], "pid");
        assert_eq!(v["scope"], "v1|:1.42|/org/a11y/atspi/accessible/1|4242");
        assert_eq!(v["window"]["frame_class"], "x11_global");
        assert_eq!(v["window"]["ref"], ":1.42/org/a11y/atspi/accessible/1");
        assert!(v["window"].get("output").is_none());
        assert!(v.get("truncated_reason").is_none());
        let e = &v["elements"][0];
        assert_eq!(e["ref"], ":1.42/org/a11y/atspi/accessible/17");
        assert_eq!(e["ax_role"], "AXButton");
        assert!(e.get("value").is_none());
        assert!(e.get("value_redacted").is_none());
        assert!(e.get("states").is_none());
        // find.identity: all five keys on every element, null included.
        assert_eq!(e["accessible_id"], json!(null));
        assert_eq!(e["depth"], 3);
        assert_eq!(e["parent_index"], 4);
        assert_eq!(e["path"], json!([0, 2, 1]));
        assert_eq!(e["unique"], true);
        assert!(v.get("window_ref_used").is_none());
        assert!(v.get("root_ref").is_none());
        assert!(e.get("child_count").is_none());
        assert_eq!(
            serde_json::to_value(TruncatedReason::Deadline).unwrap(),
            "deadline"
        );
        assert_eq!(
            serde_json::to_value(Coords::WindowOnly).unwrap(),
            "window_only"
        );
    }

    #[test]
    fn doctor_enable_shapes() {
        let d = AtspiDoctor {
            bus: true,
            is_enabled: false,
            screen_reader: false,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            json!({"bus": true, "is_enabled": false, "screen_reader": false,
                   "features": features()})
        );
        // Also on the error path (a bridge-side timeout builds it from Default).
        let e = AtspiDoctor {
            error: Some("timed out".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&e).unwrap()["features"],
            json!(features())
        );
        let e = EnableResult {
            previous: false,
            changed: true,
            screen_reader: false,
            reason: None,
            holders: 1,
        };
        assert_eq!(
            serde_json::to_value(Outcome::Ok(e)).unwrap(),
            json!({"previous": false, "changed": true, "screen_reader": false, "holders": 1})
        );
        let a = ActionResult {
            ok: None,
            action: "click".into(),
            method: "dispatched".into(),
            error: None,
            post: None,
            delivery: Delivery::SentUnverified,
            already: None,
        };
        assert_eq!(
            serde_json::to_value(a).unwrap(),
            json!({"ok": null, "action": "click", "method": "dispatched",
                   "delivery": "sent_unverified"})
        );
        let u: Outcome<ActionResult> = Outcome::Unavailable(
            Unavailable::new(Reason::ElementChanged, "h").with_delivery(Delivery::NotSent),
        );
        assert_eq!(
            serde_json::to_value(u).unwrap(),
            json!({"unavailable": "element_changed", "hint": "h", "delivery": "not_sent"})
        );
        let mut range =
            Unavailable::new(Reason::ValueOutOfRange, "h").with_delivery(Delivery::NotSent);
        range.range = Some(ValueRange {
            min: 0.0,
            max: 100.0,
        });
        assert_eq!(
            serde_json::to_value(Outcome::<ActionResult>::Unavailable(range)).unwrap(),
            json!({"unavailable": "value_out_of_range", "hint": "h", "delivery": "not_sent",
                   "range": {"min": 0.0, "max": 100.0}})
        );
        let ensured = ActionResult {
            ok: Some(true),
            action: "ensure_checked".into(),
            method: "none".into(),
            error: None,
            post: Some(PostState {
                focused: false,
                checked: Some(true),
                value: None,
                value_redacted: false,
                expanded: None,
                selected: Some(false),
            }),
            delivery: Delivery::NotSent,
            already: Some(true),
        };
        assert_eq!(
            serde_json::to_value(ensured).unwrap(),
            json!({"ok": true, "action": "ensure_checked", "method": "none",
                   "post": {"focused": false, "checked": true, "selected": false},
                   "delivery": "not_sent", "already": true})
        );
        for (a, n) in [
            (Action::Ensure(plan::Goal::Unchecked), "ensure_unchecked"),
            (Action::Ensure(plan::Goal::Expanded), "ensure_expanded"),
            (Action::Ensure(plan::Goal::Collapsed), "ensure_collapsed"),
            (Action::Ensure(plan::Goal::Selected), "ensure_selected"),
            (Action::ScrollTo, "scroll_to"),
            (Action::SetValue(1.0), "set_value"),
        ] {
            assert_eq!(a.name(), n);
        }
    }

    #[test]
    fn requests_deserialize_with_defaults() {
        let r: FindRequest =
            serde_json::from_value(json!({"window": {"pid": 7, "x11": true}, "role": "AXButton"}))
                .unwrap();
        assert_eq!(r.window.pid, Some(7));
        assert!(r.window.x11);
        assert!(!r.all);
        assert_eq!(r.max_nodes, None);
    }

    #[test]
    fn blocking_works_inside_a_runtime() {
        // Must not panic with "Cannot start a runtime from within a runtime".
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let r = blocking::action("not a ref", &Action::Focus, "v1|:1.1|/a|-");
            assert!(r.is_err());
        });
    }
}
