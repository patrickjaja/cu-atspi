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
//! let req = ax.request(std::io::stdin().lock())?;  // ActionRequest; Usage -> exit 2
//! println!("{}", cu_atspi::features_json());       // ax-features
//! ```

use std::io::Read;

use crate::request::{ActionKind, ActionRequest, RequestError, action_from_stdin};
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
    /// The action (`click`, `focus`, `set-text`).
    #[arg(long, value_parser = parse_action_kind)]
    pub action: ActionKind,
}

impl AxActionFlags {
    /// The full request, reading stdin when the action needs it. A
    /// [`RequestError::Usage`] exits 2, [`RequestError::Io`] exits 1.
    pub fn request(&self, stdin: impl Read) -> Result<ActionRequest, RequestError> {
        Ok(ActionRequest {
            element_ref: self.element_ref.clone(),
            scope: self.scope.clone(),
            action: action_from_stdin(self.action, stdin)?,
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
            }
        );
        let Cmd::AxFind { ax, .. } = parse(&["ax-find", "--window", "1"]).unwrap() else {
            panic!()
        };
        assert_eq!(ax, AxFindFlags::default());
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
        let req = ax.request(" hi\n".as_bytes()).unwrap();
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
        assert_eq!(ax.request(&b"ignored"[..]).unwrap().action, Action::Click);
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
