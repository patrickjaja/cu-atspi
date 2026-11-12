//! Public request and result types. Every result serializes to the JSON shape
//! the bridges print on stdout (see README.md).

use serde::{Deserialize, Serialize};

/// A rectangle in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    pub(crate) fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    /// AT-SPI reports `(-1,-1,-1,-1)` or `i32::MIN` origins for objects without
    /// a geometry; those are not usable.
    pub(crate) fn usable(&self) -> bool {
        self.width > 0 && self.height > 0 && self.x > i32::MIN / 2 && self.y > i32::MIN / 2
    }

    pub(crate) fn translated(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.width,
            self.height,
        )
    }
}

/// What the bridge knows about the target window, from its own `windows` data.
/// Every field is optional; the more is known, the better the lookup.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowHint {
    /// The bridge's window id. Echoed into [`FindResult::window`].
    pub id: Option<String>,
    /// The bridge's output name. Echoed into [`FindResult::window`].
    pub output: Option<String>,
    /// Process id of the window's client (X11 `_NET_WM_PID`, KWin `pid`, sway/Hyprland IPC).
    pub pid: Option<u32>,
    /// Wayland app id / desktop file name (e.g. `org.gnome.TextEditor`).
    pub app_id: Option<String>,
    /// X11 WM_CLASS class or instance, or KWin `resourceClass`.
    pub wm_class: Option<String>,
    /// Window title as the window manager reports it.
    pub title: Option<String>,
    /// Window rectangle including server-side decorations, global logical px.
    pub rect_screen_logical: Option<Rect>,
    /// Client area (without server-side decorations), global logical px, when known.
    pub client_rect_screen_logical: Option<Rect>,
    /// The bridge runs on an X11 session: AT-SPI SCREEN coordinates are global.
    pub x11: bool,
}

/// `ax-find` request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindRequest {
    pub window: WindowHint,
    /// AX role (`AXButton`, `button`) or AT-SPI role (`push button`, `push_button`).
    /// When set, the interactive filter is not applied.
    pub role: Option<String>,
    /// Case-insensitive substring of the element's name or description.
    pub title_contains: Option<String>,
    /// Return every element, not only interactive ones (`--all`).
    pub all: bool,
    /// Also walk and return elements that are not `showing` (collapsed menus, hidden tabs).
    pub include_hidden: bool,
    /// Node budget for the walk. Default 300, clamped to 1..=2000.
    pub max_nodes: Option<usize>,
    /// Depth budget for the walk. Default 32, clamped to 1..=64.
    pub max_depth: Option<u32>,
    /// `--window-ref`: the `window.ref` of an earlier find of this window.
    /// Used instead of the title-based window choice only when it is a
    /// showing, non-defunct toplevel of the matched app; else ignored.
    pub window_ref: Option<String>,
    /// `--deadline-ms`: walk limit from the command's start, clamped to
    /// 100..=5000; the command ends within `n + 2000` ms.
    pub deadline_ms: Option<u64>,
    /// `--root-ref`: walk only below this element of the window
    /// (requires `root_scope`).
    pub root_ref: Option<String>,
    /// `--scope` with `--root-ref`: the scope of the find that listed it.
    pub root_scope: Option<String>,
    /// `--skeleton`: list every node with children instead of the
    /// interactive filter; elements carry `child_count`.
    pub skeleton: bool,
}

/// An action on an element `ref` returned by [`crate::find`].
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// AT-SPI Action interface: the first of `click|press|activate|jump|toggle`.
    Click,
    /// `Component.GrabFocus`.
    Focus,
    /// `EditableText.SetTextContents`, falling back to delete + insert.
    /// The text comes from the caller (bridges read it from stdin, never argv).
    SetText(String),
    /// Bring the element to a state; nothing is sent when it is already there.
    Ensure(crate::plan::Goal),
    /// `Component.ScrollTo(ANYWHERE)`.
    ScrollTo,
    /// Write `Value.CurrentValue` (refused outside the element's range).
    SetValue(f64),
}

/// `--expect-json`: what `ax-find` printed for the element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expect {
    pub role: String,
    pub name: String,
    pub accessible_id: Option<String>,
}

/// Whether a call that can change the app was made (`ax-action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Nothing that can change the app was called. Safe to retry.
    NotSent,
    /// A call was made and its effect is unknown (no reply, element gone,
    /// or a read-back that does not confirm the goal). Do not repeat blindly.
    SentUnverified,
    /// A call was made and the toolkit replied.
    Sent,
}

impl Delivery {
    /// For a result: a reply (`ok` true or false) is `sent`, no reply is `sent_unverified`.
    pub fn of_reply(ok: Option<bool>) -> Delivery {
        match ok {
            Some(_) => Delivery::Sent,
            None => Delivery::SentUnverified,
        }
    }
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Click => "click",
            Action::Focus => "focus",
            Action::SetText(_) => "set_text",
            Action::Ensure(crate::plan::Goal::Checked) => "ensure_checked",
            Action::Ensure(crate::plan::Goal::Unchecked) => "ensure_unchecked",
            Action::Ensure(crate::plan::Goal::Expanded) => "ensure_expanded",
            Action::Ensure(crate::plan::Goal::Collapsed) => "ensure_collapsed",
            Action::Ensure(crate::plan::Goal::Selected) => "ensure_selected",
            Action::ScrollTo => "scroll_to",
            Action::SetValue(_) => "set_value",
        }
    }
}

/// Why a request could not be served. Serialized as `{"unavailable": "<reason>", "hint": "..."}`;
/// bridges print it with exit 0 so the caller can hand it to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// No session bus, or `org.a11y.Bus` is neither running nor activatable,
    /// or the accessibility bus refused the connection.
    NoAtspiBus,
    /// The app is on the bus but exposes only a window skeleton (Chromium/Electron).
    NoTreeExposed,
    /// No accessible application matched the window.
    AppNotFound,
    /// Several windows of the matched app matched; `candidates` lists their titles.
    AmbiguousWindow,
    /// The element ref is not inside the window the `scope` names.
    OutOfScope,
    /// The element ref no longer resolves (object gone or `defunct`).
    StaleElement,
    /// The element exposes no click-like AT-SPI action.
    NoAction,
    /// `set_text` on an element that is not editable text.
    NotEditable,
    /// A screen reader is running; the accessibility switch was left alone.
    ScreenReaderActive,
    /// `--expect-json` did not match the element at the ref.
    ElementChanged,
    /// `ensure-*`, `scroll-to` or `set-value` has no supported way on this element.
    UnsupportedAction,
    /// The goal needs pointer or keyboard input (Qt native combo popup on Wayland).
    RequiresInput,
    /// `set-value` outside the element's range; `range` gives it.
    ValueOutOfRange,
}

impl Reason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Reason::NoAtspiBus => "no_atspi_bus",
            Reason::NoTreeExposed => "no_tree_exposed",
            Reason::AppNotFound => "app_not_found",
            Reason::AmbiguousWindow => "ambiguous_window",
            Reason::OutOfScope => "out_of_scope",
            Reason::StaleElement => "stale_element",
            Reason::NoAction => "no_action",
            Reason::NotEditable => "not_editable",
            Reason::ScreenReaderActive => "screen_reader_active",
            Reason::ElementChanged => "element_changed",
            Reason::UnsupportedAction => "unsupported_action",
            Reason::RequiresInput => "requires_input",
            Reason::ValueOutOfRange => "value_out_of_range",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unavailable {
    pub unavailable: Reason,
    pub hint: String,
    /// Candidate window titles for `ambiguous_window`; element action names for `no_action`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// Set on every `ax-action` answer; absent on the other commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// `value_out_of_range`: the element's range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<ValueRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ValueRange {
    pub min: f64,
    pub max: f64,
}

impl Unavailable {
    pub fn new(reason: Reason, hint: impl Into<String>) -> Self {
        Self {
            unavailable: reason,
            hint: hint.into(),
            candidates: Vec::new(),
            delivery: None,
            range: None,
        }
    }

    pub fn with_candidates(mut self, candidates: Vec<String>) -> Self {
        self.candidates = candidates;
        self
    }

    pub fn with_delivery(mut self, delivery: Delivery) -> Self {
        self.delivery = Some(delivery);
        self
    }
}

/// Either the result or a structured `unavailable` answer. Serializes untagged:
/// the result's own object, or `{"unavailable": ..., "hint": ...}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Outcome<T> {
    Ok(T),
    Unavailable(Unavailable),
}

impl<T> Outcome<T> {
    pub fn unavailable(reason: Reason, hint: impl Into<String>) -> Self {
        Outcome::Unavailable(Unavailable::new(reason, hint))
    }

    pub fn ok(self) -> Option<T> {
        match self {
            Outcome::Ok(value) => Some(value),
            Outcome::Unavailable(_) => None,
        }
    }

    pub fn reason(&self) -> Option<Reason> {
        match self {
            Outcome::Ok(_) => None,
            Outcome::Unavailable(u) => Some(u.unavailable),
        }
    }
}

/// `doctor.atspi`. Never fails; `error` says why a probe could not answer.
/// `Default` carries this build's `features`, so a bridge-side fallback
/// (`..Default::default()`) still reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtspiDoctor {
    /// `org.a11y.Bus` is running or activatable on the session bus.
    pub bus: bool,
    /// `org.a11y.Status.IsEnabled` (false when the bus is not running yet).
    pub is_enabled: bool,
    /// A screen reader is active (property, desktop setting or process).
    pub screen_reader: bool,
    /// Live holders of our IsEnabled lease (absent when there is no lease).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_holders: Option<usize>,
    /// This doctor run found a lease without live holders and restored IsEnabled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored_stale_lease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The `ax-features` list of this build (same as [`crate::features`]).
    #[serde(default = "feature_strings")]
    pub features: Vec<String>,
}

fn feature_strings() -> Vec<String> {
    crate::features().iter().map(|f| (*f).to_string()).collect()
}

impl Default for AtspiDoctor {
    fn default() -> Self {
        AtspiDoctor {
            bus: false,
            is_enabled: false,
            screen_reader: false,
            lease_holders: None,
            restored_stale_lease: false,
            error: None,
            features: feature_strings(),
        }
    }
}

/// `ax-enable --holder-pid <pid>`. Always pair with `ax-restore --holder-pid <pid>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnableResult {
    pub previous: bool,
    pub changed: bool,
    pub screen_reader: bool,
    /// `joined`, `already_enabled` or `screen_reader_active` when this call wrote nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Live holders of the lease after this call (0 = no lease: nothing of ours to restore).
    pub holders: usize,
}

/// `ax-restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResult {
    pub restored: bool,
    pub is_enabled: bool,
    /// `nothing_to_restore`, `other_holders`, `not_ours` or `screen_reader_active`
    /// when nothing was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Live holders still in the lease.
    pub holders_left: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coords {
    /// `rect_screen` is set on elements: global logical px.
    Screen,
    /// Only `rect_window` (relative to the window frame) is known.
    WindowOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncatedReason {
    Nodes,
    Depth,
    Deadline,
}

/// How the window frame's AT-SPI extents relate to the bridge's window rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameClass {
    /// X11 session: AT-SPI SCREEN coordinates are global.
    X11Global,
    /// Frame extents equal the decorated window rect.
    GlobalFrame,
    /// Frame extents equal the client rect, globally positioned.
    GlobalClient,
    /// Frame at (0,0) with the client size: coordinates are window-local.
    ClientLocal,
    /// No unique mapping; positions stay window-relative.
    Unknown,
}

/// How the app was matched. `app_id`/`name` while the hint had a pid means
/// the pid did not own any accessible app (Flatpak proxy, helper process):
/// treat the match with more suspicion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    Pid,
    AppId,
    Name,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolkit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(rename = "ref")]
    pub element_ref: String,
    /// The bridge's window rect, echoed back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect_screen: Option<Rect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub frame_class: FrameClass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    /// BFS visit order inside the window walk (window frame = 0). Stable for an
    /// unchanged tree, so it can be shown to the model as `[N]`.
    pub index: u32,
    /// `<bus name><object path>`; pass to [`crate::action`].
    #[serde(rename = "ref")]
    pub element_ref: String,
    /// AT-SPI role name, e.g. `push button`.
    pub role: String,
    /// AX-style role, e.g. `AXButton`.
    pub ax_role: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// Text or numeric value preview. Never set for password or terminal roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The element holds a value that was deliberately not read (password).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub value_redacted: bool,
    /// Relative to the window frame's top-left corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect_window: Option<Rect>,
    /// Global logical px; only when `coords == "screen"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect_screen: Option<Rect>,
    /// `Accessible.AccessibleId`; null when missing or empty, or redacted
    /// (descendant of a terminal).
    #[serde(default)]
    pub accessible_id: Option<String>,
    /// Levels below the walk root (a direct child of the window frame is 1).
    #[serde(default)]
    pub depth: u32,
    /// `index` of the nearest ancestor that is also listed; null when none is.
    #[serde(default)]
    pub parent_index: Option<u32>,
    /// Child positions from the walk root down (`path.len() == depth`).
    /// Layout hint only, never identity.
    #[serde(default)]
    pub path: Vec<u32>,
    /// No other walked node has the same role, name and accessible id; null
    /// when the walk did not see the whole window.
    #[serde(default)]
    pub unique: Option<bool>,
    /// `Accessible.ChildCount`; only in `--skeleton` results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindResult {
    pub app: AppInfo,
    pub matched_by: MatchedBy,
    /// Opaque; pass unchanged to [`crate::action`] (`ax-action --scope <s>`).
    pub scope: String,
    pub window: WindowInfo,
    pub coords: Coords,
    pub elements: Vec<Element>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<TruncatedReason>,
    /// Nodes visited by the walk.
    pub total_seen: usize,
    /// Present only when the request had `--window-ref`: whether it was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_ref_used: Option<bool>,
    /// The `--root-ref` this walk started at (absent for a whole-window walk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostState {
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub value_redacted: bool,
    /// Present when the element is expandable or reports expanded / collapsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// Present when the element is selectable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResult {
    /// What the toolkit answered; `null` when the call was dispatched but did
    /// not reply in time (a modal dialog opened by the action blocks the reply).
    pub ok: Option<bool>,
    /// `click`, `focus` or `set_text`.
    pub action: String,
    /// How it was done: `action:<name>`, `grab_focus`, `set_text_contents`,
    /// `delete_insert`, or `dispatched` (no reply in time).
    pub method: String,
    /// Why `ok` is false, when known (e.g. a failed delete + insert fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<PostState>,
    /// `sent` after a reply, `sent_unverified` without one.
    pub delivery: Delivery,
    /// `ensure-*` only: the element was already in the goal state (nothing sent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already: Option<bool>,
}

/// A runtime failure (bridges exit 1). Missing pieces are [`Outcome::Unavailable`] instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
