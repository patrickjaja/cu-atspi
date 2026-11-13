//! Action scope: an element ref may only be acted on inside the window that
//! `find` resolved. The scope travels as one opaque string
//! `v1|<unique bus name>|<window object path>|<peer pid or ->`.

use std::future::Future;

use crate::bus::{CallError, ObjRef};

/// Longest Parent chain walked from an element up to its window.
pub const MAX_PARENT_STEPS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub bus: String,
    pub window_path: String,
    pub pid: Option<u32>,
}

impl Scope {
    pub fn encode(&self) -> String {
        let pid = self.pid.map_or_else(|| "-".to_string(), |p| p.to_string());
        format!("v1|{}|{}|{}", self.bus, self.window_path, pid)
    }

    /// Only unique bus names (`:1.42`) are accepted: a well-known name can
    /// move to another process.
    pub fn parse(s: &str) -> Option<Scope> {
        let mut parts = s.split('|');
        if parts.next()? != "v1" {
            return None;
        }
        let bus = parts.next()?;
        let path = parts.next()?;
        let pid = parts.next()?;
        if parts.next().is_some() || !bus.starts_with(':') {
            return None;
        }
        let window = ObjRef::parse(&format!("{bus}{path}"))?;
        let pid = match pid {
            "-" => None,
            p => Some(p.parse().ok()?),
        };
        Some(Scope {
            bus: window.bus,
            window_path: window.path,
            pid,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeCheck {
    Inside,
    /// Not under the scoped window (other app, other window, or too deep).
    Outside,
    /// The object vanished during the walk.
    Gone,
}

/// `--root-ref --scope`: the window `find` resolved must be the window the
/// scope names (same unique bus, same window path, same app pid).
pub fn names_window(scope: &Scope, window: &ObjRef, pid: Option<u32>) -> bool {
    scope.bus.starts_with(':')
        && window.bus == scope.bus
        && window.path == scope.window_path
        && pid == scope.pid
}

/// Static part: same unique bus.
pub fn same_bus(scope: &Scope, element: &ObjRef) -> bool {
    scope.bus.starts_with(':') && element.bus == scope.bus
}

/// Walk `Parent` from `element` (at most [`MAX_PARENT_STEPS`]) until the
/// scoped window path is reached on the same bus.
///
/// A null reference before the window is reached means the object was
/// detached from the tree (GTK 3 keeps a destroyed widget's accessible on the
/// bus with a null Parent and no `defunct` state): [`ScopeCheck::Gone`], so the
/// caller answers `stale_element` and sends nothing. Only the application
/// root's own null parent ends a chain [`ScopeCheck::Outside`] (the chain
/// went through another window). Either answer acts on nothing, so an app
/// that fakes a null Parent only gets "list the window again".
pub async fn reaches_window<F, Fut>(scope: &Scope, element: &ObjRef, parent: F) -> ScopeCheck
where
    F: Fn(ObjRef) -> Fut,
    Fut: Future<Output = Result<ObjRef, CallError>>,
{
    if !same_bus(scope, element) {
        return ScopeCheck::Outside;
    }
    if element.is_null() {
        return ScopeCheck::Gone;
    }
    let mut cur = element.clone();
    for _ in 0..=MAX_PARENT_STEPS {
        if cur.path == scope.window_path {
            return ScopeCheck::Inside;
        }
        let at_root = cur.path == crate::bus::ROOT_PATH;
        match parent(cur).await {
            Ok(p) if !p.is_null() && p.bus == scope.bus => cur = p,
            Ok(p) if p.is_null() && !at_root => return ScopeCheck::Gone,
            Ok(_) => return ScopeCheck::Outside,
            Err(CallError::Gone(_)) => return ScopeCheck::Gone,
            Err(_) => return ScopeCheck::Outside,
        }
    }
    ScopeCheck::Outside
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn r(bus: &str, path: &str) -> ObjRef {
        ObjRef {
            bus: bus.into(),
            path: path.into(),
        }
    }

    #[test]
    fn encode_parse_round_trip_and_rejects() {
        let s = Scope {
            bus: ":1.42".into(),
            window_path: "/org/a11y/atspi/accessible/1".into(),
            pid: Some(4242),
        };
        assert_eq!(s.encode(), "v1|:1.42|/org/a11y/atspi/accessible/1|4242");
        assert_eq!(Scope::parse(&s.encode()), Some(s.clone()));
        let none = Scope { pid: None, ..s };
        assert_eq!(Scope::parse(&none.encode()), Some(none));
        for bad in [
            "",
            "v2|:1.42|/a|1",
            "v1|org.a11y.atspi.Registry|/a|1",
            "v1|:1.42|/a|x",
            "v1|:1.42|/a|1|extra",
            "v1|:1.42|not-a-path|1",
        ] {
            assert_eq!(Scope::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn root_scope_must_name_the_resolved_window() {
        let s = Scope {
            bus: ":1.3".into(),
            window_path: "/w".into(),
            pid: Some(7),
        };
        assert!(names_window(&s, &r(":1.3", "/w"), Some(7)));
        assert!(!names_window(&s, &r(":1.3", "/w2"), Some(7)));
        assert!(!names_window(&s, &r(":1.4", "/w"), Some(7)));
        assert!(!names_window(&s, &r(":1.3", "/w"), Some(8)));
        assert!(!names_window(&s, &r(":1.3", "/w"), None));
        let no_pid = Scope { pid: None, ..s };
        assert!(names_window(&no_pid, &r(":1.3", "/w"), None));
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    #[test]
    fn parent_walk() {
        let scope = Scope {
            bus: ":1.3".into(),
            window_path: "/w".into(),
            pid: None,
        };
        let tree: HashMap<&str, ObjRef> = [
            ("/btn", r(":1.3", "/box")),
            ("/box", r(":1.3", "/w")),
            ("/w", r(":1.3", "/org/a11y/atspi/accessible/root")),
            ("/other", r(":1.3", "/w2")),
            ("/w2", r(":1.3", "/org/a11y/atspi/accessible/root")),
            (
                "/org/a11y/atspi/accessible/root",
                r("", "/org/a11y/atspi/null"),
            ),
            ("/loop", r(":1.3", "/loop")),
            // A destroyed widget still on the bus: GTK 3 clears its Parent.
            ("/detached", r(":1.3", "/org/a11y/atspi/null")),
            ("/in-detached", r(":1.3", "/detached")),
            // A null reference with an empty bus name, as some toolkits send.
            ("/orphan", r("", "/org/a11y/atspi/null")),
        ]
        .into();
        let parent = |o: ObjRef| {
            let next = tree.get(o.path.as_str()).cloned();
            async move { next.ok_or_else(|| CallError::Gone("gone".into())) }
        };
        rt().block_on(async {
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/btn"), parent).await,
                ScopeCheck::Inside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/w"), parent).await,
                ScopeCheck::Inside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/other"), parent).await,
                ScopeCheck::Outside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.9", "/btn"), parent).await,
                ScopeCheck::Outside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/loop"), parent).await,
                ScopeCheck::Outside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/vanished"), parent).await,
                ScopeCheck::Gone
            );
            for detached in ["/detached", "/in-detached", "/orphan"] {
                assert_eq!(
                    reaches_window(&scope, &r(":1.3", detached), parent).await,
                    ScopeCheck::Gone,
                    "{detached}"
                );
            }
            // The application root's null parent is the top of every chain:
            // a chain through another window ends there, Outside.
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/w2"), parent).await,
                ScopeCheck::Outside
            );
            assert_eq!(
                reaches_window(&scope, &r(":1.3", "/org/a11y/atspi/null"), parent).await,
                ScopeCheck::Gone
            );
        });
    }
}
