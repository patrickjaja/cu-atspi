//! Window frame classification: how the AT-SPI extents of a window frame map
//! to the bridge's global window rect.
//!
//! On X11, AT-SPI SCREEN coordinates are global. On native Wayland a client
//! does not know where it is, so toolkits report window-local coordinates
//! (often a frame at 0,0), and some report the decorated or client rect
//! globally (XWayland clients, KWin with its own bookkeeping). We accept a
//! mapping only when it is unique; anything else stays `window_only`.

use crate::types::{FrameClass, Rect};

/// Pixel tolerance for "same edge" (rounding under fractional scaling).
const TOL: i64 = 2;
/// Largest plausible server-side border on the left, right and bottom.
const MAX_SIDE_BORDER: i64 = 16;
/// Largest plausible server-side title bar.
const MAX_TITLE_BAR: i64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMapping {
    pub class: FrameClass,
    /// Add to an AT-SPI SCREEN rect to get global logical px.
    pub dx: i32,
    pub dy: i32,
}

impl FrameMapping {
    pub const UNKNOWN: FrameMapping = FrameMapping {
        class: FrameClass::Unknown,
        dx: 0,
        dy: 0,
    };

    pub fn is_screen(&self) -> bool {
        self.class != FrameClass::Unknown
    }

    pub fn to_screen(&self, rect: Rect) -> Option<Rect> {
        self.is_screen().then(|| rect.translated(self.dx, self.dy))
    }
}

fn near(a: i32, b: i32) -> bool {
    (i64::from(a) - i64::from(b)).abs() <= TOL
}

fn same_pos(a: &Rect, b: &Rect) -> bool {
    near(a.x, b.x) && near(a.y, b.y)
}

fn same_size(a: &Rect, b: &Rect) -> bool {
    near(a.width, b.width) && near(a.height, b.height)
}

fn at_origin(a: &Rect) -> bool {
    near(a.x, 0) && near(a.y, 0)
}

/// `inner` sits inside `outer` with gaps that look like server-side decorations.
fn plausibly_decorated_inside(inner: &Rect, outer: &Rect) -> bool {
    let left = i64::from(inner.x) - i64::from(outer.x);
    let top = i64::from(inner.y) - i64::from(outer.y);
    let right = outer.right() - inner.right();
    let bottom = outer.bottom() - inner.bottom();
    let gaps_ok = (-TOL..=MAX_SIDE_BORDER).contains(&left)
        && (-TOL..=MAX_TITLE_BAR).contains(&top)
        && (-TOL..=MAX_SIDE_BORDER).contains(&right)
        && (-TOL..=MAX_SIDE_BORDER).contains(&bottom);
    gaps_ok && !same_size(inner, outer)
}

const X11_GLOBAL: FrameMapping = FrameMapping {
    class: FrameClass::X11Global,
    dx: 0,
    dy: 0,
};

/// X11: SCREEN coordinates are global, but a toolkit scale the X server does
/// not know about (`GDK_SCALE`, `QT_SCALE_FACTOR`) makes them disagree with
/// the window manager's geometry. Accept them only when the frame lines up
/// with the window (or client) rect; without a rect there is nothing to check.
fn classify_x11(atspi: Rect, window: Option<Rect>, client: Option<Rect>) -> FrameMapping {
    let Some(window) = window else {
        return X11_GLOBAL;
    };
    if !atspi.usable() {
        return FrameMapping::UNKNOWN;
    }
    let matches_frame = same_pos(&atspi, &window) && same_size(&atspi, &window);
    let matches_client = match client {
        Some(c) => same_pos(&atspi, &c) && same_size(&atspi, &c),
        None => plausibly_decorated_inside(&atspi, &window),
    };
    if matches_frame || matches_client {
        X11_GLOBAL
    } else {
        FrameMapping::UNKNOWN
    }
}

/// `--window-ref` picked the window: may the hint's rects (which describe
/// the window the bridge resolved) map its coordinates? Yes when the hint
/// has no title or the ref window still carries it (whitespace and dashes
/// normalized, case-insensitive); otherwise only when, on X11, the ref
/// window's global extents match the hint's window or client rect within
/// 2 px. Else the ref may name another window of the app, and the result
/// must stay `window_only`. A hint without a rect has nothing to misplace.
pub fn window_ref_geometry_ok(
    hint_title: Option<&str>,
    ref_title: &str,
    x11: bool,
    ref_extents: Option<Rect>,
    window: Option<Rect>,
    client: Option<Rect>,
) -> bool {
    let Some(hint) = hint_title.filter(|t| !t.trim().is_empty()) else {
        return true;
    };
    let window = window.filter(Rect::usable);
    let client = client.filter(Rect::usable);
    // Without a rect the hint gives no geometry to misplace.
    if (window.is_none() && client.is_none()) || crate::window::same_title(hint, ref_title) {
        return true;
    }
    let Some(ext) = ref_extents.filter(Rect::usable) else {
        return false;
    };
    x11 && [window, client]
        .into_iter()
        .flatten()
        .any(|r| same_pos(&ext, &r) && same_size(&ext, &r))
}

// TODO(#306 item 9): GTK3 CSD windows report frame extents that include the
// client-side shadow (e.g. -26,-23 around the visible window). Accept a
// frame larger than the window rect by a symmetric shadow margin and offset
// by it, once measured on real GNOME/KDE setups.

/// Classify the frame's AT-SPI SCREEN extents `atspi` against the bridge's
/// decorated window rect `window` and, when known, its client rect `client`.
pub fn classify_frame(
    atspi: Rect,
    window: Option<Rect>,
    client: Option<Rect>,
    x11: bool,
) -> FrameMapping {
    let window = window.filter(Rect::usable);
    let client = client.filter(Rect::usable);
    if x11 {
        return classify_x11(atspi, window, client);
    }
    if !atspi.usable() {
        return FrameMapping::UNKNOWN;
    }
    let Some(window) = window else {
        return FrameMapping::UNKNOWN;
    };

    let mut candidates: Vec<FrameMapping> = Vec::new();
    let mut push = |class, dx, dy| candidates.push(FrameMapping { class, dx, dy });

    if same_pos(&atspi, &window) && same_size(&atspi, &window) {
        push(FrameClass::GlobalFrame, 0, 0);
    }
    match client {
        Some(client) => {
            if same_pos(&atspi, &client) && same_size(&atspi, &client) {
                push(FrameClass::GlobalClient, 0, 0);
            }
            if at_origin(&atspi) && same_size(&atspi, &client) {
                push(FrameClass::ClientLocal, client.x, client.y);
            }
        }
        None => {
            // Without a client rect a frame at the origin may be local, so a
            // global client match is accepted there only if the window is
            // itself at the origin with the same size (already GlobalFrame).
            if plausibly_decorated_inside(&atspi, &window) && !at_origin(&atspi) {
                push(FrameClass::GlobalClient, 0, 0);
            }
            if at_origin(&atspi) && same_size(&atspi, &window) {
                push(FrameClass::ClientLocal, window.x, window.y);
            }
        }
    }

    let Some(first) = candidates.first().copied() else {
        return FrameMapping::UNKNOWN;
    };
    if candidates
        .iter()
        .all(|c| c.dx == first.dx && c.dy == first.dy)
    {
        first
    } else {
        FrameMapping::UNKNOWN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(x, y, w, h)
    }

    struct Case {
        name: &'static str,
        atspi: Rect,
        window: Option<Rect>,
        client: Option<Rect>,
        x11: bool,
        class: FrameClass,
        offset: (i32, i32),
    }

    #[test]
    fn classification_table() {
        let cases = [
            Case {
                name: "x11 without a window rect: global",
                atspi: r(5, 5, 10, 10),
                window: None,
                client: None,
                x11: true,
                class: FrameClass::X11Global,
                offset: (0, 0),
            },
            Case {
                name: "x11 frame equals window rect",
                atspi: r(100, 50, 800, 600),
                window: Some(r(100, 50, 800, 600)),
                client: None,
                x11: true,
                class: FrameClass::X11Global,
                offset: (0, 0),
            },
            Case {
                name: "x11 client inside decorated rect",
                atspi: r(100, 80, 800, 600),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: true,
                class: FrameClass::X11Global,
                offset: (0, 0),
            },
            Case {
                name: "x11 GDK_SCALE=2 halves the extents: unknown",
                atspi: r(50, 25, 400, 300),
                window: Some(r(100, 50, 800, 600)),
                client: None,
                x11: true,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "no window rect",
                atspi: r(0, 0, 800, 600),
                window: None,
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "frame equals decorated rect",
                atspi: r(100, 50, 800, 630),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::GlobalFrame,
                offset: (0, 0),
            },
            Case {
                name: "frame equals decorated rect within 2px",
                atspi: r(101, 49, 799, 631),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::GlobalFrame,
                offset: (0, 0),
            },
            Case {
                name: "global client with client rect",
                atspi: r(104, 80, 792, 596),
                window: Some(r(100, 50, 800, 630)),
                client: Some(r(104, 80, 792, 596)),
                x11: false,
                class: FrameClass::GlobalClient,
                offset: (0, 0),
            },
            Case {
                name: "global client without client rect (title bar 30)",
                atspi: r(100, 80, 800, 600),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::GlobalClient,
                offset: (0, 0),
            },
            Case {
                name: "client local with client rect",
                atspi: r(0, 0, 800, 600),
                window: Some(r(100, 50, 800, 630)),
                client: Some(r(100, 80, 800, 600)),
                x11: false,
                class: FrameClass::ClientLocal,
                offset: (100, 80),
            },
            Case {
                name: "client local, undecorated (CSD) window",
                atspi: r(0, 0, 800, 600),
                window: Some(r(300, 200, 800, 600)),
                client: None,
                x11: false,
                class: FrameClass::ClientLocal,
                offset: (300, 200),
            },
            Case {
                name: "client local smaller than decorated rect, no client rect: unknown",
                atspi: r(0, 0, 800, 600),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "maximized with title bar at origin, no client rect: unknown",
                atspi: r(0, 0, 1920, 1050),
                window: Some(r(0, 0, 1920, 1080)),
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "window at origin, same size: global frame and local agree",
                atspi: r(0, 0, 1920, 1080),
                window: Some(r(0, 0, 1920, 1080)),
                client: None,
                x11: false,
                class: FrameClass::GlobalFrame,
                offset: (0, 0),
            },
            Case {
                name: "maximized at origin with client rect: local wins uniquely",
                atspi: r(0, 0, 1920, 1050),
                window: Some(r(0, 0, 1920, 1080)),
                client: Some(r(0, 30, 1920, 1050)),
                x11: false,
                class: FrameClass::ClientLocal,
                offset: (0, 30),
            },
            Case {
                name: "unrelated extents",
                atspi: r(-26, -23, 852, 680),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "unusable atspi extents",
                atspi: r(-1, -1, -1, -1),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
            Case {
                name: "inside but gap too large for decorations",
                atspi: r(300, 300, 200, 200),
                window: Some(r(100, 50, 800, 630)),
                client: None,
                x11: false,
                class: FrameClass::Unknown,
                offset: (0, 0),
            },
        ];
        for case in cases {
            let m = classify_frame(case.atspi, case.window, case.client, case.x11);
            assert_eq!(m.class, case.class, "{}", case.name);
            assert_eq!((m.dx, m.dy), case.offset, "{}", case.name);
        }
    }

    #[test]
    fn window_ref_geometry_needs_the_same_title_or_x11_extents() {
        let rect = Some(r(100, 50, 800, 630));
        let client = Some(r(100, 80, 800, 600));
        let ok = |hint: Option<&str>, title: &str, x11: bool, ext: Option<Rect>| {
            window_ref_geometry_ok(hint, title, x11, ext, rect, client)
        };
        // The ref window still carries the hint's title: the rect is its own.
        assert!(ok(Some("Notes - Editor"), "Notes - Editor", false, None));
        assert!(ok(
            Some("Notes \u{2014} Editor"),
            "notes  - editor",
            false,
            None
        ));
        // No hint title: nothing to compare against.
        assert!(ok(None, "Other", false, None));
        assert!(ok(Some("  "), "Other", false, None));
        // Another title: the hint's rect may be another window's.
        assert!(!ok(Some("Notes - Editor"), "Settings", false, None));
        assert!(!ok(
            Some("Notes - Editor"),
            "Notes",
            false,
            Some(r(100, 50, 800, 630))
        ));
        // X11: the ref window's global extents prove it is the same window.
        assert!(ok(
            Some("Notes - Editor"),
            "Settings",
            true,
            Some(r(101, 49, 800, 630))
        ));
        assert!(ok(
            Some("Notes - Editor"),
            "Settings",
            true,
            Some(r(100, 80, 800, 600))
        ));
        assert!(!ok(
            Some("Notes - Editor"),
            "Settings",
            true,
            Some(r(500, 50, 800, 630))
        ));
        assert!(!ok(Some("Notes - Editor"), "Settings", true, None));
        // No hint rect: nothing of the hint is mapped (X11 SCREEN is global).
        assert!(window_ref_geometry_ok(
            Some("A"),
            "B",
            true,
            Some(r(100, 50, 800, 630)),
            None,
            None
        ));
    }

    #[test]
    fn to_screen_only_when_classified() {
        let m = classify_frame(r(0, 0, 800, 600), Some(r(300, 200, 800, 600)), None, false);
        assert_eq!(m.to_screen(r(10, 20, 30, 40)), Some(r(310, 220, 30, 40)));
        assert_eq!(FrameMapping::UNKNOWN.to_screen(r(10, 20, 30, 40)), None);
    }
}
