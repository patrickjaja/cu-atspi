//! Pure element identity (`find.identity`, `action.expect`): the redacted
//! accessible id, uniqueness counting, the nearest listed ancestor, and the
//! `--expect-json` comparison. The bus layer feeds them what it read.

use std::collections::{HashMap, HashSet};

use crate::types::Expect;
use crate::walk::{Taint, name_in};

/// The accessible id as printed: null when missing or empty, and for
/// descendants of a terminal (their names are blanked too).
pub fn accessible_id_in(raw: Option<&str>, taint: Taint) -> Option<String> {
    if taint == Taint::Terminal {
        return None;
    }
    raw.filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// `role`, `name`, `accessible_id` exactly as printed (after redaction).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdentityKey {
    pub role: String,
    pub name: String,
    pub accessible_id: Option<String>,
}

impl IdentityKey {
    /// The key of a node read under `taint` (inherited from its ancestors).
    pub fn of(role: &str, raw_name: &str, raw_id: Option<&str>, taint: Taint) -> IdentityKey {
        IdentityKey {
            role: role.to_string(),
            name: name_in(raw_name, taint),
            accessible_id: accessible_id_in(raw_id, taint),
        }
    }
}

/// How often each identity occurred among the walked nodes.
#[derive(Debug, Default)]
pub struct IdentityCounts {
    counts: HashMap<IdentityKey, u32>,
    /// A node could not be read: a twin may have been missed.
    incomplete: bool,
}

impl IdentityCounts {
    pub fn add(&mut self, key: IdentityKey) {
        *self.counts.entry(key).or_insert(0) += 1;
    }

    /// A walked node whose facts could not be read.
    pub fn missed(&mut self) {
        self.incomplete = true;
    }

    /// `unique` for a listed element. `None` when the walk did not see the
    /// whole window (truncated, rooted) or missed a node; a key that was
    /// never counted is not unique (fail closed).
    pub fn unique(&self, key: &IdentityKey, whole_window: bool) -> Option<bool> {
        if !whole_window || self.incomplete {
            return None;
        }
        Some(self.counts.get(key).copied() == Some(1))
    }
}

/// The `index` of the nearest listed ancestor. `ancestors` are walk indices,
/// root first.
pub fn nearest_listed(ancestors: &[u32], listed: &HashSet<u32>) -> Option<u32> {
    ancestors.iter().rev().copied().find(|i| listed.contains(i))
}

/// Does the element still match `--expect-json`? `taint` is inherited from
/// its ancestors (as in `ax-find`), so a descendant of a terminal compares
/// as `name: ""` and `accessible_id: null`.
pub fn expect_matches(
    expect: &Expect,
    role: &str,
    raw_name: &str,
    raw_id: Option<&str>,
    taint: Taint,
) -> bool {
    let key = IdentityKey::of(role, raw_name, raw_id, taint);
    key.role == expect.role && key.name == expect.name && key.accessible_id == expect.accessible_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessible_id_redaction() {
        assert_eq!(
            accessible_id_in(Some("wrap-toggle"), Taint::None),
            Some("wrap-toggle".into())
        );
        assert_eq!(
            accessible_id_in(Some("id"), Taint::Secret),
            Some("id".into())
        );
        assert_eq!(accessible_id_in(Some("id"), Taint::Terminal), None);
        assert_eq!(accessible_id_in(Some(""), Taint::None), None);
        assert_eq!(accessible_id_in(Some("  "), Taint::None), None);
        assert_eq!(accessible_id_in(None, Taint::None), None);
    }

    fn key(role: &str, name: &str, id: Option<&str>) -> IdentityKey {
        IdentityKey::of(role, name, id, Taint::None)
    }

    #[test]
    fn uniqueness_counts_every_walked_node() {
        let mut c = IdentityCounts::default();
        c.add(key("push button", "OK", None));
        c.add(key("push button", "OK", None));
        c.add(key("push button", "OK", Some("ok-2")));
        c.add(key("check box", "OK", None));
        assert_eq!(c.unique(&key("push button", "OK", None), true), Some(false));
        assert_eq!(
            c.unique(&key("push button", "OK", Some("ok-2")), true),
            Some(true)
        );
        assert_eq!(c.unique(&key("check box", "OK", None), true), Some(true));
        // Never counted: not unique.
        assert_eq!(c.unique(&key("label", "x", None), true), Some(false));
        // Truncated or rooted: unknown.
        assert_eq!(c.unique(&key("check box", "OK", None), false), None);
        c.missed();
        assert_eq!(c.unique(&key("check box", "OK", None), true), None);
    }

    #[test]
    fn terminal_lines_are_twins_after_redaction() {
        // Two terminal rows with different text both print as name "" and
        // id null: they are not unique, so nothing can tell them apart.
        let mut c = IdentityCounts::default();
        let a = IdentityKey::of("label", "$ ls", Some("row1"), Taint::Terminal);
        let b = IdentityKey::of("label", "$ rm", Some("row2"), Taint::Terminal);
        assert_eq!(a, b);
        c.add(a.clone());
        c.add(b);
        assert_eq!(c.unique(&a, true), Some(false));
    }

    #[test]
    fn nearest_listed_ancestor() {
        let listed: HashSet<u32> = [3, 7].into();
        assert_eq!(nearest_listed(&[0, 3, 5, 7, 9], &listed), Some(7));
        assert_eq!(nearest_listed(&[0, 3, 5], &listed), Some(3));
        assert_eq!(nearest_listed(&[0, 2], &listed), None);
        assert_eq!(nearest_listed(&[], &listed), None);
    }

    #[test]
    fn expect_compares_exactly_after_redaction() {
        let e = Expect {
            role: "check box".into(),
            name: "Word wrap".into(),
            accessible_id: Some("wrap-toggle".into()),
        };
        assert!(expect_matches(
            &e,
            "check box",
            "Word wrap",
            Some("wrap-toggle"),
            Taint::None
        ));
        assert!(!expect_matches(
            &e,
            "check box",
            "word wrap",
            Some("wrap-toggle"),
            Taint::None
        ));
        assert!(!expect_matches(
            &e,
            "toggle button",
            "Word wrap",
            Some("wrap-toggle"),
            Taint::None
        ));
        assert!(!expect_matches(
            &e,
            "check box",
            "Word wrap",
            None,
            Taint::None
        ));
        assert!(!expect_matches(
            &e,
            "check box",
            "Word wrap",
            Some("other"),
            Taint::None
        ));
        // Inside a terminal: compares as "" / null, so the printed values match.
        let t = Expect {
            role: "label".into(),
            name: String::new(),
            accessible_id: None,
        };
        assert!(expect_matches(
            &t,
            "label",
            "$ secret",
            Some("row"),
            Taint::Terminal
        ));
        assert!(!expect_matches(
            &t,
            "label",
            "$ secret",
            Some("row"),
            Taint::None
        ));
        // An empty id reads as null.
        assert!(expect_matches(&t, "label", "", Some(""), Taint::None));
    }
}
