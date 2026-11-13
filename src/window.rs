//! Pure app and window matching.

use atspi_common::Role;

use crate::roles::normalize;
use crate::types::{Rect, WindowHint};

/// Name candidates from the hint's app id and WM_CLASS, normalized.
/// `org.gnome.TextEditor` yields `orggnometexteditor` and `texteditor`.
pub fn app_needles(hint: &WindowHint) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        let n = normalize(s);
        if n.len() >= 2 && !out.contains(&n) {
            out.push(n);
        }
    };
    for raw in [hint.app_id.as_deref(), hint.wm_class.as_deref()]
        .into_iter()
        .flatten()
    {
        let raw = raw.trim().trim_end_matches(".desktop");
        if raw.is_empty() {
            continue;
        }
        add(raw);
        if let Some(last) = raw.rsplit('.').next() {
            add(last);
        }
    }
    out
}

/// Does an AT-SPI application name match one of the needles?
pub fn app_name_matches(app_name: &str, needles: &[String]) -> bool {
    let name = normalize(app_name);
    if name.len() < 2 {
        return false;
    }
    needles.iter().any(|needle| {
        name == *needle
            || (needle.len() >= 4 && name.contains(needle.as_str()))
            || (name.len() >= 4 && needle.contains(name.as_str()))
    })
}

pub fn is_window_role(role: Role) -> bool {
    matches!(
        role,
        Role::Frame | Role::Window | Role::Dialog | Role::FileChooser | Role::Alert
    )
}

/// One toplevel candidate (a window-role child of a matched app root).
#[derive(Debug, Clone)]
pub struct WindowCandidate {
    pub title: String,
    pub showing: bool,
    pub extents: Option<Rect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowChoice {
    One(usize),
    Ambiguous(Vec<String>),
    None,
}

fn near_rect(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= 2
        && (a.y - b.y).abs() <= 2
        && (a.width - b.width).abs() <= 2
        && (a.height - b.height).abs() <= 2
}

/// Pick the window: among showing windows (all windows if none is showing),
/// title rules in order - exact, case-insensitive, the unique window whose
/// name contains the title, the unique window whose name is contained in the
/// title. A tie at the first matching rule is broken by geometry (X11 / global
/// extents equal to the bridge rect); otherwise it is ambiguous. A title that
/// matches no rule is `None`. Without a title, a single window is the answer.
/// Title for comparison: whitespace runs (including no-break and other
/// Unicode spaces) collapsed to one space, Unicode dashes and minus signs
/// folded to `-`. Qt reports "Welcome  \u{2014} KWrite" (two spaces) where
/// KWin's caption is "Welcome \u{2014} KWrite".
pub fn normalize_title(title: &str) -> String {
    let folded: String = title
        .chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{fe58}' | '\u{fe63}' | '\u{ff0d}' => '-',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The same window title after [`normalize_title`], ignoring case.
pub fn same_title(a: &str, b: &str) -> bool {
    normalize_title(a).to_lowercase() == normalize_title(b).to_lowercase()
}

/// `lenient_single`: the app was matched by pid. If it has exactly one
/// showing window, that window is the answer even when no title rule
/// matches (the title then only disambiguates between several windows).
pub fn choose_window(
    candidates: &[WindowCandidate],
    title: Option<&str>,
    rect: Option<Rect>,
    lenient_single: bool,
) -> WindowChoice {
    if candidates.is_empty() {
        return WindowChoice::None;
    }
    let any_showing = candidates.iter().any(|c| c.showing);
    let pool: Vec<usize> = (0..candidates.len())
        .filter(|i| !any_showing || candidates[*i].showing)
        .collect();
    let titles = |idx: &[usize]| -> Vec<String> {
        idx.iter().map(|i| candidates[*i].title.clone()).collect()
    };
    let tiebreak = |tied: Vec<usize>| -> WindowChoice {
        if tied.len() == 1 {
            return WindowChoice::One(tied[0]);
        }
        if let Some(rect) = rect {
            let geo: Vec<usize> = tied
                .iter()
                .copied()
                .filter(|i| candidates[*i].extents.is_some_and(|e| near_rect(&e, &rect)))
                .collect();
            if geo.len() == 1 {
                return WindowChoice::One(geo[0]);
            }
        }
        WindowChoice::Ambiguous(titles(&tied))
    };

    let title = title.map(normalize_title).filter(|t| !t.is_empty());
    if let Some(title) = title.as_deref() {
        let lower = title.to_lowercase();
        let rules: [&dyn Fn(&str) -> bool; 4] = [
            &|name| name == title,
            &|name| name.to_lowercase() == lower,
            &|name| !name.is_empty() && name.to_lowercase().contains(&lower),
            &|name| name.chars().count() >= 3 && lower.contains(&name.to_lowercase()),
        ];
        for rule in rules {
            let hits: Vec<usize> = pool
                .iter()
                .copied()
                .filter(|i| rule(&normalize_title(&candidates[*i].title)))
                .collect();
            if !hits.is_empty() {
                return tiebreak(hits);
            }
        }
        // A title that matches nothing is no match: never fall back to
        // another window (and never list unrelated titles) - except the one
        // showing window of an app matched by its pid.
        if lenient_single && pool.len() == 1 && candidates[pool[0]].showing {
            return WindowChoice::One(pool[0]);
        }
        return WindowChoice::None;
    }
    tiebreak(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(app_id: Option<&str>, wm_class: Option<&str>) -> WindowHint {
        WindowHint {
            app_id: app_id.map(Into::into),
            wm_class: wm_class.map(Into::into),
            ..Default::default()
        }
    }

    fn w(title: &str) -> WindowCandidate {
        WindowCandidate {
            title: title.into(),
            showing: true,
            extents: None,
        }
    }

    #[test]
    fn needles_from_app_id_and_class() {
        let n = app_needles(&hint(
            Some("org.gnome.TextEditor.desktop"),
            Some("Mousepad"),
        ));
        assert_eq!(n, vec!["orggnometexteditor", "texteditor", "mousepad"]);
        assert!(app_needles(&hint(None, Some(" "))).is_empty());
    }

    #[test]
    fn app_names_match_loosely_but_not_trivially() {
        let n = app_needles(&hint(Some("org.gnome.TextEditor"), None));
        assert!(app_name_matches("gnome-text-editor", &n));
        assert!(app_name_matches("Text Editor", &n));
        assert!(!app_name_matches("gedit", &n));
        let n = app_needles(&hint(None, Some("firefox")));
        assert!(app_name_matches("Firefox", &n));
        assert!(!app_name_matches("x", &n));
        let n = app_needles(&hint(Some("org.kde.kate"), None));
        assert!(app_name_matches("kate", &n));
        assert!(!app_name_matches("kwrite", &n));
    }

    #[test]
    fn title_rules_in_order() {
        let c = [w("Notes - Editor"), w("notes - editor (2)"), w("Settings")];
        assert_eq!(
            choose_window(&c, Some("Notes - Editor"), None, false),
            WindowChoice::One(0)
        );
        assert_eq!(
            choose_window(&c, Some("SETTINGS"), None, false),
            WindowChoice::One(2)
        );
        assert_eq!(
            choose_window(&c, Some("(2)"), None, false),
            WindowChoice::One(1)
        );
        // name contained in a longer WM title (KWin appends the app name)
        assert_eq!(
            choose_window(&c, Some("Settings \u{2014} Editor"), None, false),
            WindowChoice::One(2)
        );
    }

    #[test]
    fn ambiguity_lists_candidates() {
        let c = [w("Untitled"), w("Untitled")];
        assert_eq!(
            choose_window(&c, Some("Untitled"), None, false),
            WindowChoice::Ambiguous(vec!["Untitled".into(), "Untitled".into()])
        );
        let c = [w("Report A"), w("Report B")];
        assert_eq!(
            choose_window(&c, Some("report"), None, false),
            WindowChoice::Ambiguous(vec!["Report A".into(), "Report B".into()])
        );
        assert_eq!(
            choose_window(&c, None, None, false),
            WindowChoice::Ambiguous(vec!["Report A".into(), "Report B".into()])
        );
    }

    #[test]
    fn geometry_breaks_ties() {
        let rect = Rect::new(10, 10, 400, 300);
        let c = [
            WindowCandidate {
                title: "Untitled".into(),
                showing: true,
                extents: Some(Rect::new(500, 10, 400, 300)),
            },
            WindowCandidate {
                title: "Untitled".into(),
                showing: true,
                extents: Some(Rect::new(10, 11, 400, 300)),
            },
        ];
        assert_eq!(
            choose_window(&c, Some("Untitled"), Some(rect), false),
            WindowChoice::One(1)
        );
    }

    #[test]
    fn titles_compare_with_collapsed_whitespace_and_folded_dashes() {
        assert_eq!(
            normalize_title(" Welcome  \u{2014} KWrite "),
            "Welcome - KWrite"
        );
        assert_eq!(normalize_title("a\u{a0}\u{2013}\tb"), "a - b");
        let c = [w("Welcome  \u{2014} KWrite"), w("Other \u{2014} KWrite")];
        assert_eq!(
            choose_window(&c, Some("Welcome \u{2014} KWrite"), None, false),
            WindowChoice::One(0)
        );
        assert_eq!(
            choose_window(&c, Some("Welcome - KWrite"), None, false),
            WindowChoice::One(0)
        );
    }

    #[test]
    fn pid_matched_single_showing_window_ignores_title_mismatch() {
        let hidden = WindowCandidate {
            title: "Hidden".into(),
            showing: false,
            extents: None,
        };
        let one = [w("Untitled"), hidden.clone()];
        assert_eq!(
            choose_window(&one, Some("Something else"), None, true),
            WindowChoice::One(0)
        );
        // Not matched by pid: no fallback.
        assert_eq!(
            choose_window(&one, Some("Something else"), None, false),
            WindowChoice::None
        );
        // Several showing windows: the title must decide.
        assert_eq!(
            choose_window(&[w("A"), w("B")], Some("Something else"), None, true),
            WindowChoice::None
        );
        // Only hidden windows: no fallback either.
        assert_eq!(
            choose_window(&[hidden], Some("Something else"), None, true),
            WindowChoice::None
        );
    }

    #[test]
    fn single_window_and_hidden_windows() {
        assert_eq!(
            choose_window(&[w("Only")], None, None, false),
            WindowChoice::One(0)
        );
        assert_eq!(
            choose_window(&[w("Only")], Some("Different"), None, false),
            WindowChoice::None
        );
        assert_eq!(
            choose_window(&[w("A"), w("B")], Some("Different"), None, false),
            WindowChoice::None
        );
        let hidden = WindowCandidate {
            title: "Hidden".into(),
            showing: false,
            extents: None,
        };
        assert_eq!(
            choose_window(&[hidden.clone(), w("Shown")], None, None, false),
            WindowChoice::One(1)
        );
        assert_eq!(
            choose_window(&[hidden], None, None, false),
            WindowChoice::One(0)
        );
        assert_eq!(choose_window(&[], None, None, false), WindowChoice::None);
    }
}
