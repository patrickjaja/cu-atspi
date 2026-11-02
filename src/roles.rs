//! AT-SPI role and state tables, AX role names, and the role filter.

use atspi_common::Role;

/// Role from the wire value. Roles newer than our table read as `Unknown`.
pub(crate) fn role_from_u32(value: u32) -> Role {
    Role::try_from(value).unwrap_or(Role::Unknown)
}

/// AT-SPI role name as at-spi2-core spells it (`atspi_role_get_name`).
/// atspi-common renamed `push button` to `button`; we keep the wire spelling.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::Button => "push button",
        other => other.name(),
    }
}

/// AX-style role (macOS vocabulary, which upstream's tool descriptions use).
pub fn ax_role(role: Role) -> &'static str {
    use Role::*;
    match role {
        Button | ToggleButton | PushButtonMenu => "AXButton",
        CheckBox => "AXCheckBox",
        RadioButton => "AXRadioButton",
        CheckMenuItem | RadioMenuItem | MenuItem | TearoffMenuItem => "AXMenuItem",
        Menu | PopupMenu => "AXMenu",
        MenuBar => "AXMenuBar",
        ComboBox | Autocomplete => "AXComboBox",
        Entry | Editbar => "AXTextField",
        PasswordText => "AXSecureTextField",
        Text | DocumentText | Paragraph => "AXTextArea",
        SpinButton => "AXIncrementor",
        Slider | Dial => "AXSlider",
        ScrollBar => "AXScrollBar",
        ScrollPane | Viewport => "AXScrollArea",
        PageTab => "AXTab",
        PageTabList => "AXTabGroup",
        List | ListBox => "AXList",
        ListItem => "AXListItem",
        Table | DocumentSpreadsheet => "AXTable",
        TableRow => "AXRow",
        TableCell => "AXCell",
        TableColumnHeader | ColumnHeader => "AXColumnHeader",
        TableRowHeader | RowHeader => "AXRowHeader",
        Tree | TreeTable => "AXOutline",
        TreeItem => "AXRow",
        Label | Static | Caption | AcceleratorLabel | DescriptionTerm | DescriptionValue => {
            "AXStaticText"
        }
        Heading => "AXHeading",
        Link => "AXLink",
        Image | Icon | DesktopIcon | Animation | ImageMap => "AXImage",
        Frame | Window | InternalFrame | InputMethodWindow => "AXWindow",
        Dialog | FileChooser | ColorChooser | FontChooser | Alert | OptionPane => "AXDialog",
        ToolBar => "AXToolbar",
        StatusBar | InfoBar | Notification => "AXStatusBar",
        ProgressBar => "AXProgressIndicator",
        LevelBar | Rating => "AXLevelIndicator",
        Separator => "AXSplitter",
        SplitPane => "AXSplitGroup",
        DocumentWeb | DocumentFrame | DocumentEmail | DocumentPresentation | HTMLContainer => {
            "AXWebArea"
        }
        Application => "AXApplication",
        ToolTip => "AXHelpTag",
        DateEditor => "AXDateField",
        Calendar => "AXGroup",
        Terminal => "AXTerminal",
        Panel | Filler | Section | Grouping | Form | Landmark | Article | Header | Footer
        | BlockQuote | Embedded | RootPane | LayeredPane | GlassPane | DirectoryPane | Page
        | TitleBar | Log | Marquee | Timer | Definition | Comment | DescriptionList | Footnote
        | Mark | Suggestion | ContentDeletion | ContentInsertion | Canvas | DrawingArea | Math
        | MathFraction | MathRoot | Subscript | Superscript | Audio | Video | CHART | Ruler
        | FocusTraversable | Arrow => "AXGroup",
        _ => "AXUnknown",
    }
}

/// Lowercase alphanumerics only: `push_button`, `Push Button`, `pushbutton` compare equal.
pub(crate) fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn strip_ax(value: &str) -> &str {
    value.strip_prefix("ax").unwrap_or(value)
}

/// Does `filter` name this role? Accepts the AX name with or without the `AX`
/// prefix (`AXButton`, `button`) and the AT-SPI name in any spelling
/// (`push button`, `push_button`, `PushButton`).
pub fn role_matches(filter: &str, role: Role) -> bool {
    let wanted = normalize(filter);
    if wanted.is_empty() {
        return true;
    }
    let atspi = normalize(role_name(role));
    let ax = normalize(ax_role(role));
    wanted == atspi || wanted == ax || strip_ax(&wanted) == strip_ax(&ax)
}

/// AT-SPI state bit positions (`AtspiStateType`), stable since at-spi2-core 2.0.
#[allow(dead_code)]
pub(crate) mod state {
    pub const ACTIVE: u32 = 1;
    pub const ARMED: u32 = 2;
    pub const BUSY: u32 = 3;
    pub const CHECKED: u32 = 4;
    pub const COLLAPSED: u32 = 5;
    pub const DEFUNCT: u32 = 6;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const EXPANDABLE: u32 = 9;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const MODAL: u32 = 16;
    pub const MULTI_LINE: u32 = 17;
    pub const PRESSED: u32 = 20;
    pub const SELECTABLE: u32 = 22;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const SINGLE_LINE: u32 = 26;
    pub const VISIBLE: u32 = 30;
    pub const INDETERMINATE: u32 = 32;
    pub const REQUIRED: u32 = 33;
    pub const INVALID_ENTRY: u32 = 36;
    pub const CHECKABLE: u32 = 41;
    pub const HAS_POPUP: u32 = 42;
    pub const READ_ONLY: u32 = 43;
}

/// An AT-SPI state set (`GetState` returns it as two u32 words, low first).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct States(pub u64);

impl States {
    pub fn from_words(words: &[u32]) -> Self {
        let lo = u64::from(words.first().copied().unwrap_or(0));
        let hi = u64::from(words.get(1).copied().unwrap_or(0));
        States(lo | (hi << 32))
    }

    pub fn from_bits(bits: &[u32]) -> Self {
        States(
            bits.iter()
                .filter(|b| **b < 64)
                .fold(0, |acc, b| acc | (1u64 << b)),
        )
    }

    pub fn has(&self, bit: u32) -> bool {
        bit < 64 && self.0 & (1u64 << bit) != 0
    }

    /// Enabled for input. Toolkits set ENABLED, SENSITIVE or both.
    pub fn enabled(&self) -> bool {
        self.has(state::ENABLED) || self.has(state::SENSITIVE)
    }

    /// The compact state list shown to the model: only states that change
    /// what the model should do, plus synthesized `disabled` / `hidden`.
    pub fn labels(&self) -> Vec<String> {
        const SHOWN: &[(u32, &str)] = &[
            (state::FOCUSED, "focused"),
            (state::CHECKED, "checked"),
            (state::INDETERMINATE, "indeterminate"),
            (state::PRESSED, "pressed"),
            (state::SELECTED, "selected"),
            (state::EXPANDED, "expanded"),
            (state::COLLAPSED, "collapsed"),
            (state::EDITABLE, "editable"),
            (state::READ_ONLY, "read_only"),
            (state::MULTI_LINE, "multi_line"),
            (state::REQUIRED, "required"),
            (state::INVALID_ENTRY, "invalid_entry"),
            (state::HAS_POPUP, "has_popup"),
            (state::MODAL, "modal"),
            (state::ACTIVE, "active"),
        ];
        let mut out: Vec<String> = SHOWN
            .iter()
            .filter(|(bit, _)| self.has(*bit))
            .map(|(_, name)| (*name).to_string())
            .collect();
        if !self.enabled() {
            out.push("disabled".into());
        }
        if !self.has(state::SHOWING) {
            out.push("hidden".into());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ax_roles_for_common_controls() {
        assert_eq!(ax_role(Role::Button), "AXButton");
        assert_eq!(ax_role(Role::ToggleButton), "AXButton");
        assert_eq!(ax_role(Role::CheckBox), "AXCheckBox");
        assert_eq!(ax_role(Role::Entry), "AXTextField");
        assert_eq!(ax_role(Role::PasswordText), "AXSecureTextField");
        assert_eq!(ax_role(Role::Text), "AXTextArea");
        assert_eq!(ax_role(Role::MenuItem), "AXMenuItem");
        assert_eq!(ax_role(Role::Frame), "AXWindow");
        assert_eq!(ax_role(Role::Terminal), "AXTerminal");
        assert_eq!(ax_role(Role::Invalid), "AXUnknown");
    }

    #[test]
    fn every_role_has_an_ax_name() {
        for value in 0..200u32 {
            let role = role_from_u32(value);
            assert!(ax_role(role).starts_with("AX"));
        }
    }

    #[test]
    fn unknown_wire_roles_become_unknown() {
        assert_eq!(role_from_u32(9999), Role::Unknown);
        assert_eq!(role_from_u32(43), Role::Button);
    }

    #[test]
    fn role_filter_accepts_ax_and_atspi_spellings() {
        for filter in [
            "AXButton",
            "axbutton",
            "button",
            "push button",
            "push_button",
            "PushButton",
        ] {
            assert!(role_matches(filter, Role::Button), "{filter}");
        }
        assert!(role_matches("AXTextField", Role::Entry));
        assert!(role_matches("entry", Role::Entry));
        assert!(role_matches("text", Role::Text));
        assert!(role_matches("AXTextArea", Role::Text));
        assert!(role_matches("check box", Role::CheckBox));
        assert!(!role_matches("AXButton", Role::CheckBox));
        assert!(!role_matches("entry", Role::Text));
        assert!(role_matches("", Role::Label));
    }

    #[test]
    fn state_words_decode_low_and_high() {
        let s = States::from_words(&[(1 << state::FOCUSED) | (1 << state::SHOWING), 1 << 11]);
        assert!(s.has(state::FOCUSED));
        assert!(s.has(state::SHOWING));
        assert!(s.has(state::READ_ONLY));
        assert!(!s.has(state::CHECKED));
    }

    #[test]
    fn labels_are_compact_and_synthesize_disabled_hidden() {
        let s = States::from_bits(&[state::ENABLED, state::SHOWING, state::FOCUSABLE]);
        assert!(s.labels().is_empty());
        let s = States::from_bits(&[state::CHECKED]);
        assert_eq!(s.labels(), vec!["checked", "disabled", "hidden"]);
    }
}
