//! Pure planner for the state-changing actions (`ensure-*`, `scroll-to`,
//! `set-value`): what to send for an element, and how to tell from a
//! read-back whether the goal was reached. No D-Bus.

use atspi_common::Role;

use crate::roles::{States, state};

/// The state an `ensure-*` action brings the element to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    Checked,
    Unchecked,
    Expanded,
    Collapsed,
    Selected,
}

impl Goal {
    /// Word for messages ("the element is not checked").
    pub fn word(self) -> &'static str {
        match self {
            Goal::Checked => "checked",
            Goal::Unchecked => "unchecked",
            Goal::Expanded => "expanded",
            Goal::Collapsed => "collapsed",
            Goal::Selected => "selected",
        }
    }
}

/// What the planner is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    Ensure(Goal),
    ScrollTo,
    SetValue,
}

/// What the planner knows about the element.
#[derive(Debug, Clone, Default)]
pub struct PlanInput<'a> {
    pub role: Option<Role>,
    pub states: States,
    /// Action names (empty without the Action interface).
    pub actions: &'a [String],
    pub component: bool,
    /// Value interface.
    pub value: bool,
    /// The parent (inside the scoped window) has the Selection interface.
    pub parent_selection: bool,
    /// The app's toolkit is Qt.
    pub qt: bool,
    /// X11 session (else Wayland).
    pub x11: bool,
}

/// The planner's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Already in the goal state: send nothing.
    NoOp,
    /// `Action.DoAction(i)`.
    DoAction(usize),
    /// `Selection.SelectChild` on the parent.
    SelectChild,
    /// `Component.ScrollTo(ANYWHERE)`.
    ScrollTo,
    /// Write `Value.CurrentValue`.
    SetValue,
    /// No supported way; the hint says why.
    Unsupported(&'static str),
    /// Needs pointer or keyboard input.
    RequiresInput,
}

/// Qt menu-bar items expose only `ShowMenu`; `open` covers other menu buttons.
const CLICK_ACTIONS: &[&str] = &[
    "click", "press", "activate", "jump", "toggle", "showmenu", "open",
];

/// The click-like fallback of `ensure-expanded` / `-collapsed` / `-selected`.
/// On a row, cell or item `activate`, `jump` or `open` run its default
/// action (open the file, follow the link), so the fallback is limited to
/// these names on button-like roles.
const BUTTON_CLICK_ACTIONS: &[&str] = &["click", "press", "showmenu"];

fn position_of(names: &[String], wanted: &[&str]) -> Option<usize> {
    let lower: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).collect();
    wanted
        .iter()
        .find_map(|want| lower.iter().position(|n| n == want))
}

/// Index of the first click-like action, by priority of `CLICK_ACTIONS`.
pub fn pick_click_action(names: &[String]) -> Option<usize> {
    position_of(names, CLICK_ACTIONS)
}

/// Roles whose click opens or picks them like a button: the only roles the
/// expand / collapse / select fallback acts on.
fn button_like(role: Role) -> bool {
    matches!(
        role,
        Role::ComboBox | Role::Button | Role::ToggleButton | Role::Menu | Role::MenuItem
    )
}

/// Rows, cells and items: `open` / `close` there are their default action,
/// not a popup.
fn row_like(role: Role) -> bool {
    matches!(
        role,
        Role::ListItem
            | Role::TreeItem
            | Role::TableCell
            | Role::TableRow
            | Role::TableColumnHeader
            | Role::TableRowHeader
            | Role::ColumnHeader
            | Role::RowHeader
    )
}

/// `click` / `press` / `ShowMenu` on a button-like element; GTK 3's
/// expander (a toggle button) and push buttons also by `activate`.
fn button_fallback(role: Role, names: &[String]) -> Option<usize> {
    if !button_like(role) {
        return None;
    }
    position_of(names, BUTTON_CLICK_ACTIONS).or_else(|| {
        matches!(role, Role::Button | Role::ToggleButton)
            .then(|| position_of(names, &["activate"]))
            .flatten()
    })
}

/// Action names that do exactly what the goal asks (Chromium and Firefox
/// name the action after its effect: `check` / `uncheck`, `expand` /
/// `collapse`, `open` / `close`, `select`). The opposite one never counts.
fn goal_names(goal: Goal, role: Role, states: &States) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = match goal {
        Goal::Checked => vec!["check"],
        Goal::Unchecked => vec!["uncheck"],
        Goal::Selected => vec!["select"],
        Goal::Expanded => vec!["expand", "expand or contract"],
        Goal::Collapsed => vec!["collapse", "expand or contract"],
    };
    if !row_like(role) {
        match goal {
            Goal::Expanded => out.push("open"),
            Goal::Collapsed => out.push("close"),
            _ => {}
        }
    }
    // Qt: "Toggle" on an expandable item; on a checkable one it would flip
    // the check box instead. A toggle button's toggle is its expander.
    let toggle_checks = checkable(role, states) && role != Role::ToggleButton;
    if matches!(goal, Goal::Expanded | Goal::Collapsed) && !toggle_checks {
        out.push("toggle");
    }
    out
}

pub fn checkable(role: Role, states: &States) -> bool {
    states.has(state::CHECKABLE)
        || matches!(
            role,
            Role::CheckBox
                | Role::RadioButton
                | Role::ToggleButton
                | Role::CheckMenuItem
                | Role::RadioMenuItem
        )
}

/// `ensure-checked`'s goal: `checked` set and `indeterminate` not.
pub fn is_checked(states: &States) -> bool {
    states.has(state::CHECKED) && !states.has(state::INDETERMINATE)
}

/// `post.expanded` is reported for these.
pub fn expandable(states: &States) -> bool {
    states.has(state::EXPANDABLE) || states.has(state::EXPANDED) || states.has(state::COLLAPSED)
}

/// `post.selected` is reported for these.
pub fn selectable(states: &States) -> bool {
    states.has(state::SELECTABLE)
}

/// Is the element in the goal state?
pub fn goal_reached(goal: Goal, states: &States) -> bool {
    match goal {
        Goal::Checked => is_checked(states),
        // `checked` not set, indeterminate or not: a checked + indeterminate
        // box is not unchecked yet.
        Goal::Unchecked => !states.has(state::CHECKED),
        Goal::Expanded => states.has(state::EXPANDED),
        Goal::Collapsed => !states.has(state::EXPANDED),
        Goal::Selected => states.has(state::SELECTED),
    }
}

fn ensure(goal: Goal, i: &PlanInput) -> Step {
    let role = i.role.unwrap_or(Role::Unknown);
    match goal {
        Goal::Checked | Goal::Unchecked => {
            if !checkable(role, &i.states) {
                return Step::Unsupported("The element cannot be checked or unchecked.");
            }
            if goal_reached(goal, &i.states) {
                return Step::NoOp;
            }
            if goal == Goal::Unchecked && matches!(role, Role::RadioButton | Role::RadioMenuItem) {
                return Step::Unsupported(
                    "A radio button is unchecked by checking another one of its group.",
                );
            }
            match position_of(i.actions, &goal_names(goal, role, &i.states))
                .or_else(|| pick_click_action(i.actions))
            {
                Some(idx) => Step::DoAction(idx),
                None => Step::Unsupported("The element has no click-like action."),
            }
        }
        Goal::Expanded | Goal::Collapsed => {
            if !expandable(&i.states) {
                return Step::Unsupported("The element cannot be expanded or collapsed.");
            }
            if goal_reached(goal, &i.states) {
                return Step::NoOp;
            }
            if role == Role::ComboBox && i.qt && !i.x11 {
                return Step::RequiresInput;
            }
            match position_of(i.actions, &goal_names(goal, role, &i.states))
                .or_else(|| button_fallback(role, i.actions))
            {
                Some(idx) => Step::DoAction(idx),
                None => Step::Unsupported(
                    "The element has no expand or collapse action, and it is not a button whose click would do it.",
                ),
            }
        }
        Goal::Selected => {
            if !selectable(&i.states) {
                return Step::Unsupported("The element cannot be selected.");
            }
            if goal_reached(goal, &i.states) {
                return Step::NoOp;
            }
            if i.parent_selection {
                return Step::SelectChild;
            }
            match position_of(i.actions, &goal_names(goal, role, &i.states))
                .or_else(|| button_fallback(role, i.actions))
            {
                Some(idx) => Step::DoAction(idx),
                None => Step::Unsupported(
                    "Neither the element's container nor the element itself offers a way to select it.",
                ),
            }
        }
    }
}

/// Pick the step for `kind` on the element `input` describes.
pub fn plan(kind: PlanKind, input: &PlanInput) -> Step {
    match kind {
        PlanKind::Ensure(goal) => ensure(goal, input),
        PlanKind::ScrollTo => {
            if input.component {
                Step::ScrollTo
            } else {
                Step::Unsupported("The element has no position to scroll to.")
            }
        }
        PlanKind::SetValue => {
            if !input.value {
                Step::Unsupported("The element has no numeric value.")
            } else if input.states.has(state::READ_ONLY) {
                Step::Unsupported("The element's value is read-only.")
            } else {
                Step::SetValue
            }
        }
    }
}

/// A requested value outside `[min, max]` is refused, never clamped. A range
/// with `min >= max` (or not finite) is unknown: the value is sent as is.
pub fn check_range(value: f64, min: Option<f64>, max: Option<f64>) -> Result<(), (f64, f64)> {
    match (min, max) {
        (Some(min), Some(max)) if min.is_finite() && max.is_finite() && min < max => {
            if value < min || value > max {
                Err((min, max))
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// Read-back of `set-value`: `|read - requested| <= max(step / 2, 1e-9 * max(1, |requested|))`.
pub fn value_matches(read: f64, requested: f64, minimum_increment: Option<f64>) -> bool {
    if !read.is_finite() {
        return false;
    }
    let half_step = minimum_increment
        .filter(|s| s.is_finite() && *s > 0.0)
        .map_or(0.0, |s| s / 2.0);
    let tolerance = half_step.max(1e-9 * requested.abs().max(1.0));
    (read - requested).abs() <= tolerance
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn input<'a>(role: Role, bits: &[u32], actions: &'a [String]) -> PlanInput<'a> {
        PlanInput {
            role: Some(role),
            states: States::from_bits(bits),
            actions,
            ..Default::default()
        }
    }

    use state::*;
    const E: PlanKind = PlanKind::Ensure(Goal::Expanded);
    const C: PlanKind = PlanKind::Ensure(Goal::Collapsed);
    const CK: PlanKind = PlanKind::Ensure(Goal::Checked);
    const UN: PlanKind = PlanKind::Ensure(Goal::Unchecked);
    const SEL: PlanKind = PlanKind::Ensure(Goal::Selected);

    fn unsupported(s: &Step) -> bool {
        matches!(s, Step::Unsupported(_))
    }

    #[test]
    fn click_action_priority() {
        assert_eq!(pick_click_action(&names(&["click"])), Some(0));
        assert_eq!(pick_click_action(&names(&["SetFocus", "Press"])), Some(1));
        assert_eq!(
            pick_click_action(&names(&["toggle", "activate", "Press"])),
            Some(2)
        );
        assert_eq!(pick_click_action(&names(&["jump", "toggle"])), Some(0));
        assert_eq!(
            pick_click_action(&names(&["SetFocus", "ShowMenu"])),
            Some(1)
        );
        assert_eq!(pick_click_action(&names(&["ShowMenu", "Press"])), Some(1));
        assert_eq!(pick_click_action(&names(&["Open"])), Some(0));
        assert_eq!(pick_click_action(&names(&["SetFocus"])), None);
        assert_eq!(pick_click_action(&[]), None);
    }

    #[test]
    fn ensure_checked_table() {
        let click = names(&["click"]);
        let toggle = names(&["SetFocus", "Toggle"]);
        let none: Vec<String> = Vec::new();
        let rows: Vec<(PlanKind, PlanInput, Step)> = vec![
            // Already in the goal state: nothing is sent.
            (CK, input(Role::CheckBox, &[CHECKED], &click), Step::NoOp),
            (UN, input(Role::CheckBox, &[], &click), Step::NoOp),
            // Checked means checked and not indeterminate; unchecked means
            // the checked bit is not set, indeterminate or not.
            (
                CK,
                input(Role::CheckBox, &[CHECKED, INDETERMINATE], &click),
                Step::DoAction(0),
            ),
            (
                CK,
                input(Role::CheckBox, &[INDETERMINATE], &click),
                Step::DoAction(0),
            ),
            (
                UN,
                input(Role::CheckBox, &[CHECKED, INDETERMINATE], &click),
                Step::DoAction(0),
            ),
            (
                UN,
                input(Role::CheckBox, &[INDETERMINATE], &click),
                Step::NoOp,
            ),
            (CK, input(Role::CheckBox, &[], &click), Step::DoAction(0)),
            (
                UN,
                input(Role::CheckBox, &[CHECKED], &toggle),
                Step::DoAction(1),
            ),
            (
                CK,
                input(Role::ToggleButton, &[], &click),
                Step::DoAction(0),
            ),
            (
                CK,
                input(Role::CheckMenuItem, &[], &click),
                Step::DoAction(0),
            ),
            // Any role with the checkable state.
            (
                CK,
                input(Role::ListItem, &[CHECKABLE], &click),
                Step::DoAction(0),
            ),
            (CK, input(Role::RadioButton, &[], &click), Step::DoAction(0)),
            (UN, input(Role::RadioButton, &[], &click), Step::NoOp),
        ];
        for (kind, i, want) in rows {
            assert_eq!(plan(kind, &i), want, "{kind:?} {:?} {:?}", i.role, i.states);
        }
        let refused = [
            (CK, input(Role::Button, &[], &click)),
            (CK, input(Role::CheckBox, &[], &none)),
            (UN, input(Role::RadioButton, &[CHECKED], &click)),
            (UN, input(Role::RadioMenuItem, &[CHECKED], &click)),
        ];
        for (kind, i) in refused {
            assert!(unsupported(&plan(kind, &i)), "{kind:?} {:?}", i.role);
        }
    }

    #[test]
    fn ensure_expanded_table() {
        let both = names(&["expand", "collapse", "activate"]);
        let toggle = names(&["toggle"]);
        let click = names(&["activate"]);
        let none: Vec<String> = Vec::new();
        let rows: Vec<(PlanKind, PlanInput, Step)> = vec![
            (
                E,
                input(Role::TreeItem, &[EXPANDABLE, EXPANDED], &both),
                Step::NoOp,
            ),
            (C, input(Role::TreeItem, &[EXPANDABLE], &both), Step::NoOp),
            (
                C,
                input(Role::TreeItem, &[EXPANDABLE, COLLAPSED], &both),
                Step::NoOp,
            ),
            (
                E,
                input(Role::TreeItem, &[EXPANDABLE, COLLAPSED], &both),
                Step::DoAction(0),
            ),
            (
                C,
                input(Role::TreeItem, &[EXPANDABLE, EXPANDED], &both),
                Step::DoAction(1),
            ),
            (
                E,
                input(Role::ToggleButton, &[EXPANDABLE], &toggle),
                Step::DoAction(0),
            ),
            (
                C,
                input(Role::ToggleButton, &[EXPANDED], &toggle),
                Step::DoAction(0),
            ),
            // Fallback on a button: GTK 3's expander has only "activate".
            (
                E,
                input(Role::ToggleButton, &[EXPANDABLE], &click),
                Step::DoAction(0),
            ),
            (
                E,
                input(Role::Button, &[EXPANDABLE], &click),
                Step::DoAction(0),
            ),
            // Reports collapsed without expandable: still expandable.
            (
                E,
                input(Role::Button, &[COLLAPSED], &click),
                Step::DoAction(0),
            ),
        ];
        for (kind, i, want) in rows {
            assert_eq!(plan(kind, &i), want, "{kind:?} {:?} {:?}", i.role, i.states);
        }
        assert!(unsupported(&plan(E, &input(Role::Button, &[], &click))));
        assert!(unsupported(&plan(
            E,
            &input(Role::TreeItem, &[EXPANDABLE], &none)
        )));
    }

    #[test]
    fn expand_never_activates_rows_cells_or_items() {
        // GTK 3 tree view cell: the direct "expand or contract".
        let cell = names(&["expand or contract", "edit", "activate"]);
        assert_eq!(
            plan(E, &input(Role::TableCell, &[EXPANDABLE], &cell)),
            Step::DoAction(0)
        );
        assert_eq!(
            plan(C, &input(Role::TableCell, &[EXPANDABLE, EXPANDED], &cell)),
            Step::DoAction(0)
        );
        // Qt checkable + expandable item with only "Toggle": toggling would
        // flip the check box, so no way to expand it.
        let toggle = names(&["Toggle"]);
        for kind in [E, C] {
            let bits: &[u32] = if kind == E {
                &[CHECKABLE, EXPANDABLE]
            } else {
                &[CHECKABLE, EXPANDABLE, EXPANDED]
            };
            assert!(unsupported(&plan(
                kind,
                &input(Role::TreeItem, bits, &toggle)
            )));
        }
        // Not checkable: toggle is the expander.
        assert_eq!(
            plan(E, &input(Role::TreeItem, &[EXPANDABLE], &toggle)),
            Step::DoAction(0)
        );
        // Rows, cells and items never fall back to a click-like action.
        for role in [
            Role::TreeItem,
            Role::ListItem,
            Role::TableCell,
            Role::TableRow,
        ] {
            for acts in [
                &["activate"][..],
                &["jump"][..],
                &["open"][..],
                &["click"][..],
                &["press"][..],
                &["ShowMenu"][..],
            ] {
                let a = names(acts);
                assert!(
                    unsupported(&plan(E, &input(role, &[EXPANDABLE], &a))),
                    "{role:?} {acts:?}"
                );
                assert!(
                    unsupported(&plan(C, &input(role, &[EXPANDABLE, EXPANDED], &a))),
                    "{role:?} {acts:?}"
                );
            }
        }
        // A button-like element falls back to click / press / ShowMenu only.
        for role in [
            Role::ComboBox,
            Role::Button,
            Role::ToggleButton,
            Role::Menu,
            Role::MenuItem,
        ] {
            let plan_e = |acts: &[&str]| plan(E, &input(role, &[EXPANDABLE], &names(acts)));
            assert_eq!(
                plan_e(&["SetFocus", "Press"]),
                Step::DoAction(1),
                "{role:?}"
            );
            assert_eq!(plan_e(&["click"]), Step::DoAction(0), "{role:?}");
            assert_eq!(plan_e(&["ShowMenu"]), Step::DoAction(0), "{role:?}");
            assert!(unsupported(&plan_e(&["jump"])), "{role:?}");
        }
        // "activate" only on a push or toggle button (GTK 3 expander), never on a menu item.
        let act = names(&["activate"]);
        assert!(unsupported(&plan(
            E,
            &input(Role::MenuItem, &[EXPANDABLE], &act)
        )));
        assert!(unsupported(&plan(
            E,
            &input(Role::ComboBox, &[EXPANDABLE], &act)
        )));
    }

    #[test]
    fn goal_aware_action_names() {
        // Chromium / Firefox name the action after what it does.
        let check = names(&["check"]);
        let uncheck = names(&["uncheck"]);
        assert_eq!(
            plan(CK, &input(Role::CheckBox, &[], &check)),
            Step::DoAction(0)
        );
        assert_eq!(
            plan(UN, &input(Role::CheckBox, &[CHECKED], &uncheck)),
            Step::DoAction(0)
        );
        // Never the opposite one.
        assert!(unsupported(&plan(
            CK,
            &input(Role::CheckBox, &[CHECKED, INDETERMINATE], &uncheck)
        )));
        assert!(unsupported(&plan(
            UN,
            &input(Role::CheckBox, &[CHECKED, INDETERMINATE], &check)
        )));
        // Case-insensitive, and preferred over a generic click.
        assert_eq!(
            plan(CK, &input(Role::CheckBox, &[], &names(&["click", "Check"]))),
            Step::DoAction(1)
        );
        let sel = names(&["Select"]);
        assert_eq!(
            plan(SEL, &input(Role::ListItem, &[SELECTABLE], &sel)),
            Step::DoAction(0)
        );
        assert_eq!(
            plan(
                E,
                &input(Role::TreeItem, &[EXPANDABLE], &names(&["Expand"]))
            ),
            Step::DoAction(0)
        );
        assert_eq!(
            plan(
                C,
                &input(
                    Role::TreeItem,
                    &[EXPANDABLE, EXPANDED],
                    &names(&["collapse"])
                )
            ),
            Step::DoAction(0)
        );
        // Firefox combo box: open / close.
        let oc = names(&["close", "open"]);
        assert_eq!(
            plan(E, &input(Role::ComboBox, &[EXPANDABLE], &oc)),
            Step::DoAction(1)
        );
        assert_eq!(
            plan(C, &input(Role::ComboBox, &[EXPANDABLE, EXPANDED], &oc)),
            Step::DoAction(0)
        );
        // The opposite name is never used.
        assert!(unsupported(&plan(
            E,
            &input(
                Role::ComboBox,
                &[EXPANDABLE],
                &names(&["close", "collapse"])
            )
        )));
        assert!(unsupported(&plan(
            C,
            &input(
                Role::ComboBox,
                &[EXPANDABLE, EXPANDED],
                &names(&["open", "expand"])
            )
        )));
        // open / close on a row or item would run its default action.
        assert!(unsupported(&plan(
            E,
            &input(Role::TreeItem, &[EXPANDABLE], &names(&["open"]))
        )));
    }

    #[test]
    fn qt_combo_popup_on_wayland_requires_input() {
        let press = names(&["Press", "ShowMenu"]);
        let mut i = input(Role::ComboBox, &[EXPANDABLE, COLLAPSED], &press);
        i.qt = true;
        assert_eq!(plan(E, &i), Step::RequiresInput);
        // Already collapsed: nothing to do, nothing sent.
        assert_eq!(plan(C, &i), Step::NoOp);
        i.states = States::from_bits(&[EXPANDABLE, EXPANDED]);
        assert_eq!(plan(C, &i), Step::RequiresInput);
        // X11 session: the popup is reachable.
        i.x11 = true;
        assert_eq!(plan(C, &i), Step::DoAction(0));
        // GTK combo box on Wayland.
        let mut g = input(Role::ComboBox, &[EXPANDABLE], &press);
        g.qt = false;
        assert_eq!(plan(E, &g), Step::DoAction(0));
        // A Qt element that is not a combo box.
        let expand = names(&["expand"]);
        let mut t = input(Role::TreeItem, &[EXPANDABLE], &expand);
        t.qt = true;
        assert_eq!(plan(E, &t), Step::DoAction(0));
    }

    #[test]
    fn ensure_selected_table() {
        let click = names(&["click"]);
        let none: Vec<String> = Vec::new();
        assert_eq!(
            plan(SEL, &input(Role::ListItem, &[SELECTABLE, SELECTED], &click)),
            Step::NoOp
        );
        let mut i = input(Role::ListItem, &[SELECTABLE], &click);
        i.parent_selection = true;
        assert_eq!(plan(SEL, &i), Step::SelectChild);
        i.parent_selection = false;
        // A row's click-like action is not a way to select it.
        assert!(unsupported(&plan(SEL, &i)));
        for acts in [
            &["activate"][..],
            &["jump"][..],
            &["open"][..],
            &["press"][..],
        ] {
            assert!(unsupported(&plan(
                SEL,
                &input(Role::ListItem, &[SELECTABLE], &names(acts))
            )));
            assert!(unsupported(&plan(
                SEL,
                &input(Role::TableCell, &[SELECTABLE], &names(acts))
            )));
        }
        // A button-like element: click / press / ShowMenu.
        assert_eq!(
            plan(
                SEL,
                &input(Role::MenuItem, &[SELECTABLE], &names(&["click"]))
            ),
            Step::DoAction(0)
        );
        assert!(unsupported(&plan(
            SEL,
            &input(Role::ListItem, &[SELECTABLE], &none)
        )));
        // Not selectable: refused even when the parent has Selection.
        let mut n = input(Role::ListItem, &[], &click);
        n.parent_selection = true;
        assert!(unsupported(&plan(SEL, &n)));
    }

    #[test]
    fn scroll_to_and_set_value() {
        let none: Vec<String> = Vec::new();
        let mut i = input(Role::Button, &[], &none);
        assert!(unsupported(&plan(PlanKind::ScrollTo, &i)));
        i.component = true;
        assert_eq!(plan(PlanKind::ScrollTo, &i), Step::ScrollTo);
        let mut s = input(Role::Slider, &[], &none);
        assert!(unsupported(&plan(PlanKind::SetValue, &s)));
        s.value = true;
        assert_eq!(plan(PlanKind::SetValue, &s), Step::SetValue);
        s.states = States::from_bits(&[READ_ONLY]);
        assert!(unsupported(&plan(PlanKind::SetValue, &s)));
    }

    #[test]
    fn goals_from_read_back() {
        let s = |b: &[u32]| States::from_bits(b);
        assert!(goal_reached(Goal::Checked, &s(&[CHECKED])));
        assert!(!goal_reached(Goal::Checked, &s(&[CHECKED, INDETERMINATE])));
        assert!(goal_reached(Goal::Unchecked, &s(&[INDETERMINATE])));
        assert!(!goal_reached(
            Goal::Unchecked,
            &s(&[CHECKED, INDETERMINATE])
        ));
        assert!(goal_reached(Goal::Unchecked, &s(&[])));
        assert!(goal_reached(Goal::Expanded, &s(&[EXPANDED])));
        assert!(!goal_reached(Goal::Collapsed, &s(&[EXPANDED, COLLAPSED])));
        assert!(goal_reached(Goal::Collapsed, &s(&[])));
        assert!(goal_reached(Goal::Selected, &s(&[SELECTED])));
        assert!(!goal_reached(Goal::Selected, &s(&[SELECTABLE])));
    }

    #[test]
    fn range_is_refused_never_clamped() {
        assert_eq!(check_range(42.5, Some(0.0), Some(100.0)), Ok(()));
        assert_eq!(check_range(0.0, Some(0.0), Some(100.0)), Ok(()));
        assert_eq!(check_range(100.0, Some(0.0), Some(100.0)), Ok(()));
        assert_eq!(
            check_range(100.5, Some(0.0), Some(100.0)),
            Err((0.0, 100.0))
        );
        assert_eq!(check_range(-1.0, Some(0.0), Some(100.0)), Err((0.0, 100.0)));
        // Unknown range: sent as is.
        assert_eq!(check_range(1e9, Some(0.0), Some(0.0)), Ok(()));
        assert_eq!(check_range(1e9, Some(5.0), Some(1.0)), Ok(()));
        assert_eq!(check_range(1e9, None, Some(1.0)), Ok(()));
        assert_eq!(check_range(1e9, Some(f64::NAN), Some(1.0)), Ok(()));
    }

    #[test]
    fn value_read_back_tolerance() {
        assert!(value_matches(42.0, 42.0, None));
        assert!(!value_matches(42.0, 42.5, None));
        assert!(value_matches(42.0, 42.4, Some(1.0)));
        assert!(!value_matches(42.0, 42.6, Some(1.0)));
        assert!(value_matches(1e12 + 1e-4, 1e12, None));
        assert!(!value_matches(f64::NAN, 1.0, None));
        assert!(value_matches(0.30000000000000004, 0.3, Some(0.0)));
    }
}
