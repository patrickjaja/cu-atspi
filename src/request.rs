//! Bridge input shared by every bridge: the `--action` names, the stdin of
//! `ax-action`, the feature list. Pure; no D-Bus. The clap structs that feed
//! these live in [`crate::cli`] (cargo feature `clap`).

use std::io::Read;

use serde::{Deserialize, Deserializer};

use crate::types::{Action, Expect};

/// Feature names this build implements (`ax-features`, `doctor.atspi.features`).
/// A name never changes meaning; a changed shape gets a new name.
pub const FEATURES: &[&str] = &[
    "find.v1",
    "action.click",
    "action.focus",
    "action.set_text",
    "find.identity",
    "action.expect",
    "find.window_ref",
    "find.deadline",
    "find.root",
    "find.skeleton",
];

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
    /// `--expect-json`: the element must still have this role, name and
    /// accessible id, else `element_changed` and nothing is sent.
    pub expect: Option<Expect>,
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

fn usage(msg: &str) -> RequestError {
    RequestError::Usage(msg.into())
}

/// A present JSON string (`null` is a type error, not "absent").
fn present_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

/// A present JSON number.
fn present_number<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    f64::deserialize(d).map(Some)
}

/// A required key whose value is a string or `null`.
fn string_or_null<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectWire {
    role: String,
    name: String,
    #[serde(deserialize_with = "string_or_null")]
    accessible_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectInput {
    expect: ExpectWire,
    #[serde(default, deserialize_with = "present_string")]
    text: Option<String>,
    #[serde(default, deserialize_with = "present_number")]
    value: Option<f64>,
}

/// The `--expect-json` stdin: exactly one UTF-8 JSON object, whitespace
/// around it allowed. `expect` with `role`, `name`, `accessible_id` is
/// required; `text` is required for `set-text` and refused otherwise;
/// `value` is refused (no action of this build takes a number). Unknown or
/// duplicate keys, wrong types and trailing data are usage errors. Error
/// messages never quote the input.
pub fn parse_expect_json(kind: ActionKind, bytes: &[u8]) -> Result<(Action, Expect), RequestError> {
    const BAD: &str = "--expect-json: stdin must be one JSON object \
        {\"expect\":{\"role\",\"name\",\"accessible_id\"}} with the keys the action needs";
    let text =
        std::str::from_utf8(bytes).map_err(|_| usage("--expect-json: stdin is not valid UTF-8"))?;
    // Shape first: serde's derive would also accept arrays for structs.
    let shape: serde_json::Value = serde_json::from_str(text).map_err(|_| usage(BAD))?;
    if !shape.is_object()
        || !shape
            .get("expect")
            .is_some_and(serde_json::Value::is_object)
    {
        return Err(usage(BAD));
    }
    // Then types, unknown and duplicate keys (a Value keeps only the last duplicate).
    let input: ExpectInput = serde_json::from_str(text).map_err(|_| usage(BAD))?;
    if input.value.is_some() {
        return Err(usage(
            "--expect-json: \"value\" is not allowed for this action",
        ));
    }
    let action = match (kind, input.text) {
        (ActionKind::SetText, Some(t)) => Action::SetText(t),
        (ActionKind::SetText, None) => {
            return Err(usage("--expect-json: \"text\" is required for set-text"));
        }
        (_, Some(_)) => {
            return Err(usage(
                "--expect-json: \"text\" is only allowed for set-text",
            ));
        }
        (ActionKind::Click, None) => Action::Click,
        (ActionKind::Focus, None) => Action::Focus,
    };
    let e = input.expect;
    Ok((
        action,
        Expect {
            role: e.role,
            name: e.name,
            accessible_id: e.accessible_id,
        },
    ))
}

/// The action and expectation for `kind`. Without `expect_json`, stdin is
/// handled by [`action_from_stdin`]; with it, by [`parse_expect_json`].
pub fn action_input(
    kind: ActionKind,
    expect_json: bool,
    stdin: impl Read,
) -> Result<(Action, Option<Expect>), RequestError> {
    if !expect_json {
        return Ok((action_from_stdin(kind, stdin)?, None));
    }
    let bytes = read_all(stdin)?;
    let (action, expect) = parse_expect_json(kind, &bytes)?;
    Ok((action, Some(expect)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect(role: &str, name: &str, id: Option<&str>) -> Expect {
        Expect {
            role: role.into(),
            name: name.into(),
            accessible_id: id.map(Into::into),
        }
    }

    #[test]
    fn expect_json_accepts_the_contract_shape() {
        let (a, e) = parse_expect_json(
            ActionKind::Click,
            br#"  {"expect": {"role": "check box", "name": "Word wrap", "accessible_id": "wrap-toggle"}}
"#,
        )
        .unwrap();
        assert_eq!(a, Action::Click);
        assert_eq!(e, expect("check box", "Word wrap", Some("wrap-toggle")));
        let (a, e) = parse_expect_json(
            ActionKind::SetText,
            br#"{"text": " t\n", "expect": {"role": "entry", "name": "", "accessible_id": null}}"#,
        )
        .unwrap();
        assert_eq!(a, Action::SetText(" t\n".into()));
        assert_eq!(e, expect("entry", "", None));
        let (a, _) = parse_expect_json(
            ActionKind::Focus,
            br#"{"expect":{"role":"r","name":"n","accessible_id":null}}"#,
        )
        .unwrap();
        assert_eq!(a, Action::Focus);
    }

    #[test]
    fn expect_json_is_strict() {
        let ok_expect = r#""expect":{"role":"r","name":"n","accessible_id":null}"#;
        let bad: Vec<(ActionKind, String)> = vec![
            (ActionKind::Click, String::new()),
            (ActionKind::Click, "null".into()),
            (ActionKind::Click, "[]".into()),
            (ActionKind::Click, r#"["r","n",null]"#.into()),
            (ActionKind::Click, "{}".into()),
            (ActionKind::Click, r#"{"expect":["r","n",null]}"#.into()),
            (
                ActionKind::Click,
                r#"{"expect":{"role":"r","name":"n"}}"#.into(),
            ),
            (
                ActionKind::Click,
                r#"{"expect":{"role":"r","accessible_id":null}}"#.into(),
            ),
            (
                ActionKind::Click,
                r#"{"expect":{"role":null,"name":"n","accessible_id":null}}"#.into(),
            ),
            (
                ActionKind::Click,
                r#"{"expect":{"role":"r","name":1,"accessible_id":null}}"#.into(),
            ),
            (
                ActionKind::Click,
                r#"{"expect":{"role":"r","name":"n","accessible_id":7}}"#.into(),
            ),
            (
                ActionKind::Click,
                r#"{"expect":{"role":"r","name":"n","accessible_id":null,"x":1}}"#.into(),
            ),
            (ActionKind::Click, format!("{{{ok_expect},\"extra\":1}}")),
            (ActionKind::Click, format!("{{{ok_expect}}} {{}}")),
            (ActionKind::Click, format!("{{{ok_expect}}}x")),
            (ActionKind::Click, format!("{{{ok_expect},{ok_expect}}}")),
            (ActionKind::Click, format!("{{{ok_expect},\"text\":\"t\"}}")),
            (ActionKind::Click, format!("{{{ok_expect},\"value\":1}}")),
            (ActionKind::SetText, format!("{{{ok_expect}}}")),
            (
                ActionKind::SetText,
                format!("{{{ok_expect},\"text\":null}}"),
            ),
            (ActionKind::SetText, format!("{{{ok_expect},\"text\":5}}")),
            (
                ActionKind::SetText,
                format!("{{{ok_expect},\"text\":\"a\",\"text\":\"b\"}}"),
            ),
        ];
        for (kind, input) in bad {
            let e = parse_expect_json(kind, input.as_bytes()).unwrap_err();
            assert!(e.is_usage(), "{input}");
        }
        let e = parse_expect_json(ActionKind::Click, &[b'{', 0xff, b'}']).unwrap_err();
        assert!(e.is_usage());
    }

    #[test]
    fn expect_json_errors_never_quote_input() {
        let secret = "hunter2-secret";
        for input in [
            format!(
                r#"{{"expect":{{"role":"r","name":"{secret}","accessible_id":null}},"text":"{secret}","{secret}":1}}"#
            ),
            format!(
                r#"{{"expect":{{"role":"r","name":"n","accessible_id":null}},"text":"{secret}"}}"#
            ),
            format!(
                r#"{{"expect":{{"role":"r","name":"n","accessible_id":"{secret}"}},"value":3}}"#
            ),
            secret.to_string(),
        ] {
            let e = parse_expect_json(ActionKind::Click, input.as_bytes()).unwrap_err();
            assert!(!e.to_string().contains(secret), "{e}");
        }
    }

    #[test]
    fn action_input_switches_on_expect_json() {
        let (a, e) = action_input(ActionKind::SetText, false, "raw {".as_bytes()).unwrap();
        assert_eq!(a, Action::SetText("raw {".into()));
        assert_eq!(e, None);
        let (a, e) = action_input(
            ActionKind::SetText,
            true,
            r#"{"expect":{"role":"entry","name":"N","accessible_id":"id"},"text":"x"}"#.as_bytes(),
        )
        .unwrap();
        assert_eq!(a, Action::SetText("x".into()));
        assert_eq!(e, Some(expect("entry", "N", Some("id"))));
        assert!(
            action_input(ActionKind::SetText, true, "raw".as_bytes())
                .unwrap_err()
                .is_usage()
        );
        // Without --expect-json, click still ignores stdin.
        assert_eq!(
            action_input(ActionKind::Click, false, Boom).unwrap().0,
            Action::Click
        );
        // With it, stdin is required for every action.
        assert!(
            !action_input(ActionKind::Click, true, Boom)
                .unwrap_err()
                .is_usage()
        );
    }

    #[test]
    fn feature_list_is_static_and_json_shaped() {
        let want = [
            "find.v1",
            "action.click",
            "action.focus",
            "action.set_text",
            "find.identity",
            "action.expect",
            "find.window_ref",
            "find.deadline",
            "find.root",
            "find.skeleton",
        ];
        assert_eq!(features(), &want);
        let v: serde_json::Value = serde_json::from_str(&features_json()).unwrap();
        assert_eq!(v, serde_json::json!({ "ax_features": want }));
        // action.expect only together with find.identity.
        assert!(!features().contains(&"action.expect") || features().contains(&"find.identity"));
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
