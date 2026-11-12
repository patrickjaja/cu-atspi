//! Shared clap flags for the bridges' `ax-find` and `ax-action` subcommands
//! (cargo feature `clap`). A bridge flattens them into its own subcommand,
//! keeps its own window selector (`--window`, gnome `--app-id` / `--title`,
//! wlroots `--expect-*`), resolves the window to a [`WindowHint`], and lets
//! the crate build the request:
//!
//! ```ignore
//! AxFind { #[arg(long)] window: String, #[command(flatten)] ax: cu_atspi::cli::AxFindFlags }
//! AxAction { #[command(flatten)] ax: cu_atspi::cli::AxActionFlags }
//! AxFeatures,
//!
//! let req = ax.request(hint);                      // FindRequest
//! let req = ax.request(x11, std::io::stdin().lock())?;  // ActionRequest; Usage -> exit 2
//! println!("{}", cu_atspi::features_json());       // ax-features
//! ```

use std::io::Read;

use crate::request::{ActionKind, ActionRequest, RequestError, action_input};
use crate::types::{FindRequest, WindowHint};

/// `ax-find` flags other than the window selector.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct AxFindFlags {
    /// Role filter: AX name ("AXButton") or AT-SPI name ("push button").
    #[arg(long)]
    pub role: Option<String>,
    /// Name or description substring, case-insensitive.
    #[arg(long)]
    pub title_contains: Option<String>,
    /// Not only interactive elements.
    #[arg(long)]
    pub all: bool,
    /// Also walk elements that are not showing.
    #[arg(long)]
    pub include_hidden: bool,
    /// Node budget (default 300, clamped to 1..=2000).
    #[arg(long)]
    pub max_nodes: Option<usize>,
    /// Depth budget (default 32, clamped to 1..=64).
    #[arg(long)]
    pub max_depth: Option<u32>,
    /// `window.ref` of an earlier ax-find of this window (feature `find.window_ref`).
    #[arg(long)]
    pub window_ref: Option<String>,
    /// Stop the walk n ms after the start (100..=5000; feature `find.deadline`).
    #[arg(long)]
    pub deadline_ms: Option<u64>,
    /// Walk only below this element ref (needs `--scope`; feature `find.root`).
    #[arg(long, requires = "scope")]
    pub root_ref: Option<String>,
    /// The `scope` of the ax-find that listed `--root-ref`.
    #[arg(long, requires = "root_ref")]
    pub scope: Option<String>,
    /// List containers only, with `child_count` (feature `find.skeleton`).
    #[arg(long, conflicts_with_all = ["role", "title_contains", "all"])]
    pub skeleton: bool,
}

impl AxFindFlags {
    /// The find request for the window the bridge resolved.
    pub fn request(&self, window: WindowHint) -> FindRequest {
        FindRequest {
            window,
            role: self.role.clone(),
            title_contains: self.title_contains.clone(),
            all: self.all,
            include_hidden: self.include_hidden,
            max_nodes: self.max_nodes,
            max_depth: self.max_depth,
            window_ref: self.window_ref.clone(),
            deadline_ms: self.deadline_ms,
            root_ref: self.root_ref.clone(),
            root_scope: self.scope.clone(),
            skeleton: self.skeleton,
        }
    }
}

fn parse_action_kind(value: &str) -> Result<ActionKind, String> {
    ActionKind::parse(value).ok_or_else(|| {
        format!(
            "invalid action {value:?}; expected one of: {}",
            ActionKind::names().join(", ")
        )
    })
}

/// `ax-action` flags. `set-text` reads its text from stdin, never argv.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub struct AxActionFlags {
    /// The `scope` value `ax-find` returned.
    #[arg(long)]
    pub scope: String,
    /// An element `ref` from that `ax-find`.
    #[arg(long = "ref")]
    pub element_ref: String,
    /// The action: `click`, `focus`, `set-text`, `ensure-checked`,
    /// `ensure-unchecked`, `ensure-expanded`, `ensure-collapsed`,
    /// `ensure-selected`, `scroll-to`, `set-value` (needs `--expect-json`).
    #[arg(long, value_parser = parse_action_kind)]
    pub action: ActionKind,
    /// stdin is one JSON object `{"expect":{role,name,accessible_id},"text"?}`
    /// (feature `action.expect`).
    #[arg(long)]
    pub expect_json: bool,
}

impl AxActionFlags {
    /// The full request, reading stdin when the action needs it. `x11`:
    /// the bridge runs on an X11 session (x11-bridge), else Wayland. A
    /// [`RequestError::Usage`] exits 2, [`RequestError::Io`] exits 1.
    pub fn request(&self, x11: bool, stdin: impl Read) -> Result<ActionRequest, RequestError> {
        let (action, expect) = action_input(self.action, self.expect_json, stdin)?;
        Ok(ActionRequest {
            element_ref: self.element_ref.clone(),
            scope: self.scope.clone(),
            action,
            expect,
            x11,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Action;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: Cmd,
    }

    #[derive(Debug, clap::Subcommand)]
    enum Cmd {
        AxFind {
            #[arg(long)]
            window: String,
            #[command(flatten)]
            ax: AxFindFlags,
        },
        AxAction {
            #[command(flatten)]
            ax: AxActionFlags,
        },
    }

    fn parse(args: &[&str]) -> Result<Cmd, clap::Error> {
        Cli::try_parse_from(std::iter::once("bridge").chain(args.iter().copied())).map(|c| c.cmd)
    }

    #[test]
    fn find_flags_parse_todays_flags() {
        let Cmd::AxFind { window, ax } = parse(&[
            "ax-find",
            "--window",
            "0x3a00007",
            "--role",
            "AXButton",
            "--title-contains",
            "save",
            "--all",
            "--include-hidden",
            "--max-nodes",
            "50",
            "--max-depth",
            "7",
        ])
        .unwrap() else {
            panic!("not ax-find")
        };
        assert_eq!(window, "0x3a00007");
        let hint = WindowHint {
            pid: Some(42),
            ..Default::default()
        };
        let req = ax.request(hint.clone());
        assert_eq!(
            req,
            FindRequest {
                window: hint,
                role: Some("AXButton".into()),
                title_contains: Some("save".into()),
                all: true,
                include_hidden: true,
                max_nodes: Some(50),
                max_depth: Some(7),
                ..Default::default()
            }
        );
        let Cmd::AxFind { ax, .. } = parse(&[
            "ax-find",
            "--window",
            "1",
            "--window-ref",
            ":1.4/org/a11y/atspi/accessible/1",
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            ax.request(WindowHint::default()).window_ref.as_deref(),
            Some(":1.4/org/a11y/atspi/accessible/1")
        );
        let Cmd::AxFind { ax, .. } = parse(&["ax-find", "--window", "1"]).unwrap() else {
            panic!()
        };
        assert_eq!(ax, AxFindFlags::default());
    }

    #[test]
    fn find_flags_deadline_root_skeleton() {
        let Cmd::AxFind { ax, .. } = parse(&[
            "ax-find",
            "--window",
            "1",
            "--deadline-ms",
            "300",
            "--root-ref",
            ":1.4/org/a11y/atspi/accessible/9",
            "--scope",
            "v1|:1.4|/org/a11y/atspi/accessible/1|7",
            "--skeleton",
            "--max-depth",
            "2",
        ])
        .unwrap() else {
            panic!()
        };
        let req = ax.request(WindowHint::default());
        assert_eq!(req.deadline_ms, Some(300));
        assert_eq!(
            req.root_ref.as_deref(),
            Some(":1.4/org/a11y/atspi/accessible/9")
        );
        assert_eq!(
            req.root_scope.as_deref(),
            Some("v1|:1.4|/org/a11y/atspi/accessible/1|7")
        );
        assert!(req.skeleton);
        assert_eq!(req.max_depth, Some(2));
        for args in [
            &["ax-find", "--window", "1", "--root-ref", "r"][..],
            &["ax-find", "--window", "1", "--scope", "s"][..],
            &[
                "ax-find",
                "--window",
                "1",
                "--skeleton",
                "--role",
                "AXButton",
            ][..],
            &[
                "ax-find",
                "--window",
                "1",
                "--skeleton",
                "--title-contains",
                "x",
            ][..],
            &["ax-find", "--window", "1", "--skeleton", "--all"][..],
            &["ax-find", "--window", "1", "--deadline-ms", "-5"][..],
        ] {
            assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn action_flags_parse_and_read_stdin() {
        let Cmd::AxAction { ax } = parse(&[
            "ax-action",
            "--scope",
            "v1|:1.2|/w|7",
            "--ref",
            ":1.2/e",
            "--action",
            "set-text",
        ])
        .unwrap() else {
            panic!()
        };
        let req = ax.request(true, " hi\n".as_bytes()).unwrap();
        assert!(req.x11);
        assert_eq!(req.scope, "v1|:1.2|/w|7");
        assert_eq!(req.element_ref, ":1.2/e");
        assert_eq!(req.action, Action::SetText(" hi\n".into()));
        let Cmd::AxAction { ax } = parse(&[
            "ax-action",
            "--scope",
            "s",
            "--ref",
            "r",
            "--action",
            "click",
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            ax.request(false, &b"ignored"[..]).unwrap().action,
            Action::Click
        );
        assert_eq!(ax.request(false, &b"ignored"[..]).unwrap().expect, None);
    }

    #[test]
    fn expect_json_flag_switches_stdin_to_json() {
        let Cmd::AxAction { ax } = parse(&[
            "ax-action",
            "--scope",
            "s",
            "--ref",
            "r",
            "--action",
            "set-text",
            "--expect-json",
        ])
        .unwrap() else {
            panic!()
        };
        let req = ax
            .request(
                false,
                r#"{"expect":{"role":"entry","name":"Name","accessible_id":null},"text":"hi"}"#
                    .as_bytes(),
            )
            .unwrap();
        assert_eq!(req.action, Action::SetText("hi".into()));
        assert_eq!(req.expect.unwrap().name, "Name");
        // Raw text is a usage error under --expect-json.
        assert!(ax.request(false, "hi".as_bytes()).unwrap_err().is_usage());
    }

    #[test]
    fn new_action_values_parse() {
        for (arg, want) in [
            ("ensure-checked", Action::Ensure(crate::plan::Goal::Checked)),
            (
                "ensure-collapsed",
                Action::Ensure(crate::plan::Goal::Collapsed),
            ),
            ("scroll-to", Action::ScrollTo),
        ] {
            let Cmd::AxAction { ax } =
                parse(&["ax-action", "--scope", "s", "--ref", "r", "--action", arg]).unwrap()
            else {
                panic!()
            };
            assert_eq!(ax.request(false, &b""[..]).unwrap().action, want);
        }
        let Cmd::AxAction { ax } = parse(&[
            "ax-action",
            "--scope",
            "s",
            "--ref",
            "r",
            "--action",
            "set-value",
        ])
        .unwrap() else {
            panic!()
        };
        // set-value without --expect-json: usage error (exit 2).
        assert!(ax.request(false, &b"42"[..]).unwrap_err().is_usage());
    }

    #[test]
    fn bad_usage_is_a_clap_error() {
        for args in [
            &[
                "ax-action",
                "--scope",
                "s",
                "--ref",
                "r",
                "--action",
                "press",
            ][..],
            &[
                "ax-action",
                "--scope",
                "s",
                "--ref",
                "r",
                "--action",
                "set_text",
            ][..],
            &["ax-action", "--scope", "s", "--action", "click"][..],
            &["ax-find", "--window", "1", "--max-nodes", "x"][..],
        ] {
            let e = parse(args).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{args:?}");
        }
    }
}
