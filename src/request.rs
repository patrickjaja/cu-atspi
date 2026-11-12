//! Bridge input shared by every bridge: the `--action` names, the stdin of
//! `ax-action`, the feature list. Pure; no D-Bus. The clap structs that feed
//! these live in [`crate::cli`] (cargo feature `clap`).

use std::io::Read;

use crate::types::Action;

/// Feature names this build implements (`ax-features`, `doctor.atspi.features`).
/// A name never changes meaning; a changed shape gets a new name.
pub const FEATURES: &[&str] = &["find.v1", "action.click", "action.focus", "action.set_text"];

/// The static feature list of this build.
pub fn features() -> &'static [&'static str] {
    FEATURES
}

/// The `ax-features` output: `{"ax_features":[...]}`. Opens nothing.
pub fn features_json() -> String {
    serde_json::json!({ "ax_features": FEATURES }).to_string()
}

/// Bad bridge input. `Usage` exits 2 (nothing was sent), `Io` exits 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    Usage(String),
    Io(String),
}

impl RequestError {
    pub fn is_usage(&self) -> bool {
        matches!(self, RequestError::Usage(_))
    }
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestError::Usage(m) | RequestError::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RequestError {}

/// An `--action` value, before its input (stdin) is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Click,
    Focus,
    SetText,
}

impl ActionKind {
    pub const ALL: &'static [ActionKind] =
        &[ActionKind::Click, ActionKind::Focus, ActionKind::SetText];

    /// The `--action` spelling.
    pub fn arg(self) -> &'static str {
        match self {
            ActionKind::Click => "click",
            ActionKind::Focus => "focus",
            ActionKind::SetText => "set-text",
        }
    }

    pub fn parse(value: &str) -> Option<ActionKind> {
        Self::ALL.iter().copied().find(|k| k.arg() == value)
    }

    /// Every accepted `--action` spelling, for usage messages.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|k| k.arg()).collect()
    }
}

/// A complete `ax-action` request.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionRequest {
    pub element_ref: String,
    pub scope: String,
    pub action: Action,
}

fn read_all(mut stdin: impl Read) -> Result<Vec<u8>, RequestError> {
    let mut bytes = Vec::new();
    stdin
        .read_to_end(&mut bytes)
        .map_err(|e| RequestError::Io(format!("failed to read stdin: {e}")))?;
    Ok(bytes)
}

/// The action for `kind`, reading stdin only when the action needs it:
/// `set-text` takes the whole stdin as UTF-8, untrimmed; other actions
/// ignore stdin. The text is never echoed in an error.
pub fn action_from_stdin(kind: ActionKind, stdin: impl Read) -> Result<Action, RequestError> {
    Ok(match kind {
        ActionKind::Click => Action::Click,
        ActionKind::Focus => Action::Focus,
        ActionKind::SetText => {
            let bytes = read_all(stdin)?;
            let text = String::from_utf8(bytes)
                .map_err(|_| RequestError::Usage("stdin text is not valid UTF-8".into()))?;
            Action::SetText(text)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_list_is_static_and_json_shaped() {
        assert_eq!(
            features(),
            &["find.v1", "action.click", "action.focus", "action.set_text"]
        );
        let v: serde_json::Value = serde_json::from_str(&features_json()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"ax_features": ["find.v1", "action.click", "action.focus", "action.set_text"]})
        );
    }

    #[test]
    fn action_names_round_trip() {
        for k in ActionKind::ALL {
            assert_eq!(ActionKind::parse(k.arg()), Some(*k));
        }
        assert_eq!(ActionKind::parse("set_text"), None);
        assert_eq!(ActionKind::parse("Click"), None);
        assert_eq!(ActionKind::names(), vec!["click", "focus", "set-text"]);
    }

    #[test]
    fn set_text_reads_all_stdin_untrimmed() {
        let a = action_from_stdin(ActionKind::SetText, "  h\u{e9}llo\n".as_bytes()).unwrap();
        assert_eq!(a, Action::SetText("  h\u{e9}llo\n".into()));
        let e = action_from_stdin(ActionKind::SetText, &[0xff, 0xfe][..]).unwrap_err();
        assert!(e.is_usage());
        assert!(!e.to_string().contains('\u{fffd}'));
    }

    struct Boom;
    impl Read for Boom {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("closed"))
        }
    }

    #[test]
    fn click_and_focus_do_not_read_stdin() {
        assert_eq!(
            action_from_stdin(ActionKind::Click, Boom).unwrap(),
            Action::Click
        );
        assert_eq!(
            action_from_stdin(ActionKind::Focus, Boom).unwrap(),
            Action::Focus
        );
        let e = action_from_stdin(ActionKind::SetText, Boom).unwrap_err();
        assert!(!e.is_usage());
    }
}
