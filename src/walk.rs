//! Pure parts of the tree walk: budgets, truncation, filters, redaction and
//! skeleton detection. The bus layer feeds them facts read over D-Bus.

use std::time::Duration;

use atspi_common::Role;

use crate::roles::{States, normalize, role_matches, state};
use crate::types::{Rect, TruncatedReason};

pub const DEFAULT_MAX_NODES: usize = 300;
pub const HARD_MAX_NODES: usize = 2000;
pub const DEFAULT_MAX_DEPTH: u32 = 32;
pub const HARD_MAX_DEPTH: u32 = 64;
pub const WALK_DEADLINE: Duration = Duration::from_secs(5);
/// Whole `find` command without `--deadline-ms`.
pub const FIND_DEADLINE: Duration = Duration::from_secs(10);
/// Time left after the walk for the detail reads.
pub const DETAIL_GRACE: Duration = Duration::from_secs(2);
pub const MIN_DEADLINE_MS: u64 = 100;
pub const MAX_DEADLINE_MS: u64 = 5000;

/// Walk and whole-command limits. Without `--deadline-ms`: a 5 s walk and a
/// 10 s command. With it (clamped to 100..=5000): the walk stops `n` ms
/// after the command started and the command ends within `n + 2000` ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindLimits {
    /// Walk limit; `None` = [`WALK_DEADLINE`] from the walk's start, capped
    /// by the command limit minus [`DETAIL_GRACE`].
    pub walk_from_start: Option<Duration>,
    pub command: Duration,
}

pub fn find_limits(deadline_ms: Option<u64>) -> FindLimits {
    match deadline_ms {
        None => FindLimits {
            walk_from_start: None,
            command: FIND_DEADLINE,
        },
        Some(n) => {
            let walk = Duration::from_millis(n.clamp(MIN_DEADLINE_MS, MAX_DEADLINE_MS));
            FindLimits {
                walk_from_start: Some(walk),
                command: walk + DETAIL_GRACE,
            }
        }
    }
}
/// Longest name, description and accessible id kept (bytes, marker included).
pub const MAX_LABEL_BYTES: usize = 4096;
/// Appended where a label was cut.
pub const LABEL_CUT_MARKER: &str = "...";

/// Cap a name, description or accessible id at [`MAX_LABEL_BYTES`], cut on
/// a char boundary with [`LABEL_CUT_MARKER`]. Applied when the value is
/// read, before identity counting and the `--expect-json` comparison.
pub fn cap_label(mut label: String) -> String {
    if label.len() <= MAX_LABEL_BYTES {
        return label;
    }
    let mut end = MAX_LABEL_BYTES - LABEL_CUT_MARKER.len();
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    label.truncate(end);
    label.push_str(LABEL_CUT_MARKER);
    label
}

/// Longest value preview we return.
pub const VALUE_PREVIEW_CHARS: usize = 200;

pub fn clamp_limits(max_nodes: Option<usize>, max_depth: Option<u32>) -> (usize, u32) {
    (
        max_nodes
            .unwrap_or(DEFAULT_MAX_NODES)
            .clamp(1, HARD_MAX_NODES),
        max_depth
            .unwrap_or(DEFAULT_MAX_DEPTH)
            .clamp(1, HARD_MAX_DEPTH),
    )
}

/// Node and depth accounting for the BFS. The first limit hit is the reason.
#[derive(Debug, Clone)]
pub struct Budget {
    pub max_nodes: usize,
    pub max_depth: u32,
    pub seen: usize,
    pub reason: Option<TruncatedReason>,
}

impl Budget {
    pub fn new(max_nodes: usize, max_depth: u32) -> Self {
        Self {
            max_nodes,
            max_depth,
            seen: 0,
            reason: None,
        }
    }

    fn hit(&mut self, reason: TruncatedReason) {
        self.reason.get_or_insert(reason);
    }

    /// May one more node be visited? Counts it when yes.
    pub fn admit_node(&mut self) -> bool {
        if self.seen >= self.max_nodes {
            self.hit(TruncatedReason::Nodes);
            return false;
        }
        self.seen += 1;
        true
    }

    /// Remaining node slots (for bounding child reads).
    pub fn remaining(&self) -> usize {
        self.max_nodes.saturating_sub(self.seen)
    }

    /// May the children of a node at `depth` (root = 0) be walked?
    pub fn admit_children(&mut self, depth: u32, child_count: i32) -> bool {
        if child_count <= 0 {
            return false;
        }
        if depth + 1 > self.max_depth {
            self.hit(TruncatedReason::Depth);
            return false;
        }
        true
    }

    /// Children the walk skipped because the node budget ran out.
    pub fn dropped_children(&mut self) {
        self.hit(TruncatedReason::Nodes);
    }

    pub fn deadline(&mut self) {
        self.hit(TruncatedReason::Deadline);
    }

    pub fn truncated(&self) -> bool {
        self.reason.is_some()
    }
}

/// Facts the filters need about one node.
#[derive(Debug, Clone, Default)]
pub struct NodeFacts {
    pub role: Option<Role>,
    pub name: String,
    pub description: String,
    pub states: States,
    pub n_actions: i32,
    pub editable_text_iface: bool,
    pub text_iface: bool,
    pub value_iface: bool,
    /// Names of the node's `labelled-by` targets (at most
    /// [`MAX_LABEL_TARGETS`]). Read only where they can change the value
    /// policy ([`wants_labels`]); empty otherwise.
    pub labels: Vec<String>,
}

impl NodeFacts {
    pub fn role(&self) -> Role {
        self.role.unwrap_or(Role::Unknown)
    }
}

/// Interactive = has an action, is editable, focusable or selectable.
pub fn is_interactive(n: &NodeFacts) -> bool {
    n.n_actions > 0
        || n.states.has(state::EDITABLE)
        || n.states.has(state::FOCUSABLE)
        || n.states.has(state::SELECTABLE)
}

/// Should this node be returned? A role filter replaces the interactive filter.
/// `title_contains` sees the name/description *after* taint blanking, so
/// repeated queries cannot probe terminal content.
pub fn matches_filter(
    n: &NodeFacts,
    role: Option<&str>,
    title_contains: Option<&str>,
    all: bool,
    taint: Taint,
) -> bool {
    let role_filter = role.map(str::trim).filter(|r| !r.is_empty());
    if let Some(filter) = role_filter {
        if !role_matches(filter, n.role()) {
            return false;
        }
    } else if !all && !is_interactive(n) {
        return false;
    }
    if let Some(needle) = title_contains.map(str::trim).filter(|t| !t.is_empty()) {
        let needle = needle.to_lowercase();
        let name = name_in(&n.name, taint).to_lowercase();
        let description = name_in(&n.description, taint).to_lowercase();
        if !name.contains(&needle) && !description.contains(&needle) {
            return false;
        }
    }
    true
}

/// Should a walked (non-root, visible) node be listed? `--skeleton` lists
/// every node with at least one child instead of the interactive filter
/// (it excludes `role`, `title_contains` and `all`).
pub fn listed(
    n: &NodeFacts,
    child_count: i32,
    skeleton: bool,
    role: Option<&str>,
    title_contains: Option<&str>,
    all: bool,
    taint: Taint,
) -> bool {
    if skeleton {
        return child_count > 0;
    }
    matches_filter(n, role, title_contains, all, taint)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValuePolicy {
    /// Read and preview the value.
    Read,
    /// A secret: never read; report `value_redacted`.
    Redacted,
    /// Nothing to read (or terminal: name only).
    Skip,
}

/// Found anywhere in the label's ASCII letters and digits, lowercased, with
/// everything else removed ("Pass word", "my_api_key", "Tokenizer").
const SECRET_JOINED: &[&str] = &[
    "password",
    "passwort",
    "passphrase",
    "passcode",
    "secret",
    "apikey",
    "token",
    "pincode",
];

/// Found anywhere in the lowercased label as written.
const SECRET_SUBSTRINGS: &[&str] = &[
    "passwd",
    "kennwort",
    "2fa",
    "einmalcode",
    "contrase\u{f1}a",
    "contrasena",
    "motdepasse",
    "senha",
    "wachtwoord",
    "has\u{142}o",
    "haslo",
    "\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}",
    "\u{30d1}\u{30b9}\u{30ef}\u{30fc}\u{30c9}",
    "\u{5bc6}\u{7801}",
    "\u{5bc6}\u{78bc}",
    "\u{be44}\u{bc00}\u{bc88}\u{d638}",
    "\u{6697}\u{8a3c}\u{756a}\u{53f7}",
];

/// A whole word of the label ([`label_words`]).
const SECRET_WORDS: &[&str] = &[
    "pin",
    "otp",
    "mfa",
    "cvv",
    "cvc",
    "totp",
    "secret",
    "token",
    "key",
    "keys",
    "apikey",
    "credential",
    "credentials",
];

/// Inside one word: a stem directly followed by a field suffix ("PINpad",
/// "otpcode", "cvvnumber").
const SECRET_STEMS: &[&str] = &["pin", "otp", "mfa", "cvv", "cvc", "totp", "secret", "token"];
const SECRET_STEM_SUFFIXES: &[&str] = &[
    "code", "pad", "number", "entry", "field", "input", "key", "phrase",
];

/// Consecutive words of the label.
const SECRET_PHRASES: &[&[&str]] = &[
    &["security", "code"],
    &["verification", "code"],
    &["recovery", "code"],
    &["backup", "code"],
    &["pass", "code"],
    &["mot", "de", "passe"],
    &["2", "fa"],
];

/// The label's words, lowercased: runs of ASCII letters and digits, split
/// where a digit run starts or ends, before an uppercase letter that follows
/// a lowercase one ("apiKey") and before the last capital of an uppercase
/// run that a lowercase letter follows ("APIKey"). Any other character
/// separates words.
fn label_words(label: &str) -> Vec<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Class {
        Lower,
        Upper,
        Digit,
    }
    fn class(c: char) -> Class {
        if c.is_ascii_digit() {
            Class::Digit
        } else if c.is_ascii_uppercase() {
            Class::Upper
        } else {
            Class::Lower
        }
    }
    let mut words = Vec::new();
    for run in label.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = run.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            if let Some(&prev) = i.checked_sub(1).and_then(|p| chars.get(p)) {
                let (p, k) = (class(prev), class(c));
                let next = chars.get(i + 1).map(|&n| class(n));
                let boundary = (p == Class::Digit) != (k == Class::Digit)
                    || (p == Class::Lower && k == Class::Upper)
                    || (p == Class::Upper && k == Class::Upper && next == Some(Class::Lower));
                if boundary {
                    words.push(std::mem::take(&mut word));
                }
            }
            word.push(c.to_ascii_lowercase());
        }
        if !word.is_empty() {
            words.push(word);
        }
    }
    words
}

/// Does a name or description mark the field as a secret? Matched case
/// insensitively; see the word lists above.
fn looks_secret(label: &str) -> bool {
    let joined = normalize(label);
    if SECRET_JOINED.iter().any(|w| joined.contains(w)) {
        return true;
    }
    let lower = label.to_lowercase();
    if SECRET_SUBSTRINGS.iter().any(|w| lower.contains(w)) {
        return true;
    }
    // "pin" between non-alphanumeric characters, in any capitalization ("pIN").
    if label
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case("pin"))
    {
        return true;
    }
    let words = label_words(label);
    words.iter().any(|w| {
        SECRET_WORDS.contains(&w.as_str())
            || SECRET_STEMS.iter().any(|stem| {
                w.match_indices(stem).any(|(at, _)| {
                    let rest = &w[at + stem.len()..];
                    SECRET_STEM_SUFFIXES.iter().any(|s| rest.starts_with(s))
                })
            })
    }) || SECRET_PHRASES.iter().any(|phrase| {
        words
            .windows(phrase.len())
            .any(|run| run.iter().zip(phrase.iter()).all(|(a, b)| a == b))
    })
}

fn text_like(role: Role) -> bool {
    matches!(
        role,
        Role::Entry
            | Role::Text
            | Role::PasswordText
            | Role::SpinButton
            | Role::ComboBox
            | Role::Editbar
            | Role::Autocomplete
            | Role::Paragraph
            | Role::DocumentText
    )
}

/// What may be read as `value`. Password roles and secret-labelled editable
/// fields are redacted; terminals are never read. A secret-labelled field
/// is one whose name, description or one of whose `labelled-by` labels
/// ([`NodeFacts::labels`]) looks like a secret.
pub fn value_policy(n: &NodeFacts) -> ValuePolicy {
    let role = n.role();
    if role == Role::Terminal {
        return ValuePolicy::Skip;
    }
    if role == Role::PasswordText {
        return ValuePolicy::Redacted;
    }
    let editable = n.states.has(state::EDITABLE) || n.editable_text_iface;
    let wants_text = n.text_iface && (editable || text_like(role));
    if !wants_text && !n.value_iface {
        return ValuePolicy::Skip;
    }
    if label_can_redact(n)
        && (looks_secret(&n.name)
            || looks_secret(&n.description)
            || n.labels.iter().any(|l| looks_secret(l)))
    {
        return ValuePolicy::Redacted;
    }
    ValuePolicy::Read
}

/// Most `labelled-by` targets whose names are read for one node; the
/// relation set's later targets are not consulted.
pub const MAX_LABEL_TARGETS: usize = 4;

/// Can the node's `labelled-by` labels change its [`value_policy`]? Only
/// where its own name or description could ([`label_can_redact`]) and the
/// value would otherwise be read: not when it is already redacted (password
/// role, secret name or description) or has nothing to read. Only then are
/// the relation set and the targets' names read.
pub fn wants_labels(n: &NodeFacts) -> bool {
    label_can_redact(n) && value_policy(n) == ValuePolicy::Read
}

/// Inherited redaction: descendants of a secret or terminal node are
/// treated like it, so a toolkit that nests the text in a child cannot leak it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Taint {
    #[default]
    None,
    Secret,
    Terminal,
}

/// The taint this node passes to its children.
pub fn child_taint(parent: Taint, n: &NodeFacts) -> Taint {
    if parent != Taint::None {
        return parent;
    }
    match n.role() {
        Role::Terminal => Taint::Terminal,
        Role::PasswordText => Taint::Secret,
        _ if value_policy(n) == ValuePolicy::Redacted => Taint::Secret,
        _ => Taint::None,
    }
}

/// The taint an element inherits from its ancestors below the window, with
/// the walk's own rule ([`child_taint`], sticky from the top). `chain` holds
/// the ancestors' facts from the window frame down to the element's parent
/// (`None`: a read failed); `reached` says the Parent chain reached the
/// window. A failed read or an incomplete chain is the strictest taint.
pub fn inherited_taint(chain: &[Option<NodeFacts>], reached: bool) -> Taint {
    if !reached {
        return Taint::Terminal;
    }
    let mut taint = Taint::None;
    for facts in chain {
        match facts {
            Some(f) => taint = child_taint(taint, f),
            None => return Taint::Terminal,
        }
    }
    taint
}

/// May the name, description or `labelled-by` labels make this node a
/// secret ([`value_policy`])? Only then must the description be read for
/// redaction (and the labels, see [`wants_labels`]).
pub fn label_can_redact(n: &NodeFacts) -> bool {
    n.states.has(state::EDITABLE) || n.editable_text_iface || text_like(n.role())
}

/// Did a child list read every child the walk had room for? `child_count`
/// is `ChildCount` (`None`: unreadable), `slots` the walk's room, `read` the
/// non-null children on the walk root's bus. A short list (failed indexed
/// reads, a reply shorter than `ChildCount`, null refs, children on another
/// bus) may hide a twin, so `unique` is unknown then.
pub fn child_list_complete(child_count: Option<i32>, slots: usize, read: usize) -> bool {
    let Some(count) = child_count else {
        return false;
    };
    read >= usize::try_from(count).unwrap_or(0).min(slots)
}

/// [`value_policy`] under an inherited taint.
pub fn value_policy_in(n: &NodeFacts, taint: Taint) -> ValuePolicy {
    match (taint, value_policy(n)) {
        (Taint::None, p) => p,
        (Taint::Terminal, _) => ValuePolicy::Skip,
        (Taint::Secret, ValuePolicy::Skip) if !n.text_iface && !n.value_iface => ValuePolicy::Skip,
        (Taint::Secret, _) => ValuePolicy::Redacted,
    }
}

/// Names inside a terminal can be screen lines: drop them.
pub fn name_in(name: &str, taint: Taint) -> String {
    if taint == Taint::Terminal {
        String::new()
    } else {
        name.to_string()
    }
}

/// Should the walk read the Text interface (vs only the Value interface)?
pub fn reads_text(n: &NodeFacts) -> bool {
    n.text_iface && (n.states.has(state::EDITABLE) || n.editable_text_iface || text_like(n.role()))
}

/// Containers that scroll their children: an element is visible only inside
/// the nearest one of these (intersected with the outer ones).
pub fn is_clip_role(role: Role) -> bool {
    matches!(
        role,
        Role::ScrollPane
            | Role::Viewport
            | Role::List
            | Role::ListBox
            | Role::Tree
            | Role::TreeTable
            | Role::Table
            | Role::DocumentFrame
            | Role::DocumentWeb
            | Role::DocumentText
    )
}

/// Intersection of two rects; `None` when they do not overlap.
pub fn intersect(a: &Rect, b: &Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    let w = i32::try_from(right - i64::from(x)).ok()?;
    let h = i32::try_from(bottom - i64::from(y)).ok()?;
    (w > 0 && h > 0).then(|| Rect::new(x, y, w, h))
}

/// The clip a node passes to its children: its own extents (for a scrolling
/// container) intersected with the clip it inherited.
pub fn child_clip(inherited: Option<Rect>, own: Option<Rect>) -> Option<Rect> {
    match (inherited, own) {
        (Some(c), Some(o)) => Some(intersect(&c, &o).unwrap_or(Rect::new(o.x, o.y, 0, 0))),
        (None, o) => o,
        (c, None) => c,
    }
}

/// `r` lies fully outside `clip` (same coordinate space). A clip with no area
/// (disjoint containers) hides everything.
pub fn outside(r: &Rect, clip: &Rect) -> bool {
    clip.width <= 0
        || clip.height <= 0
        || r.right() <= i64::from(clip.x)
        || r.bottom() <= i64::from(clip.y)
        || i64::from(r.x) >= clip.right()
        || i64::from(r.y) >= clip.bottom()
}

/// Keep an element? `extents` and `clip` are AT-SPI SCREEN extents; `frame`
/// is the window frame (fallback clip). Scrolled-out rows still report
/// `showing`, so this is the only way to drop them.
pub fn keep_visible(
    extents: Option<Rect>,
    clip: Option<Rect>,
    frame: Option<Rect>,
    include_hidden: bool,
) -> bool {
    if include_hidden {
        return true;
    }
    let Some(r) = extents else { return true };
    match clip.or(frame) {
        Some(c) => !outside(&r, &c),
        None => true,
    }
}

/// Trim, drop U+FFFC child placeholders, cap the length.
pub fn preview(text: &str) -> Option<String> {
    let cleaned: String = text.chars().filter(|c| *c != '\u{fffc}').collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    let mut out: String = cleaned.chars().take(VALUE_PREVIEW_CHARS).collect();
    if cleaned.chars().count() > VALUE_PREVIEW_CHARS {
        out.push_str("...");
    }
    Some(out)
}

pub fn format_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn skeleton_role(role: Role) -> bool {
    matches!(
        role,
        Role::Frame
            | Role::Window
            | Role::Filler
            | Role::Panel
            | Role::RedundantObject
            | Role::Unknown
            | Role::Invalid
            | Role::InternalFrame
            | Role::RootPane
            | Role::LayeredPane
            | Role::Application
            | Role::DocumentWeb
            | Role::DocumentFrame
    )
}

/// Chromium/Electron without renderer accessibility expose only an
/// application -> frame -> (a few empty containers) skeleton.
/// `below_root` = roles of every node visited under the window frame.
pub fn is_skeleton(below_root: &[Role]) -> bool {
    below_root.len() <= 8 && below_root.iter().all(|r| skeleton_role(*r))
}

pub const SKELETON_HINT: &str = "The app exposes no accessibility tree. Chromium/Electron apps \
expose a tree only when started with --force-renderer-accessibility. Use a screenshot instead.";

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(role: Role, bits: &[u32]) -> NodeFacts {
        NodeFacts {
            role: Some(role),
            states: States::from_bits(bits),
            ..Default::default()
        }
    }

    /// Labels whose field value must be withheld: whole words and short
    /// words inside identifiers, compounds, phrases, other languages.
    const SECRET_LABELS: &[&str] = &[
        "Password",
        "PASSWORD",
        "Enter your password",
        "Confirm password",
        "Wi-Fi password",
        "Passwordless",
        "One-time password",
        "password_hash",
        "PassWord",
        "passwd",
        "Passwd",
        "Passphrase",
        "passPhrase",
        "Passcode",
        "pass code",
        "Pass Code",
        "pass-code",
        "Passwort",
        "Neues Passwort",
        "Kennwort",
        "Einmalkennwort",
        "Einmalcode",
        "Key",
        "KEY",
        "Key:",
        "Keys",
        "key1",
        "Key name",
        "Key ID",
        "keyName",
        "key_name",
        "API key",
        "apiKey",
        "APIKey",
        "API-KEY",
        "License key",
        "Product key",
        "Private key",
        "Public key",
        "SSH key",
        "Recovery key",
        "Access key",
        "Access key ID",
        "Network key",
        "WPA key",
        "Security key",
        "Shortcut key",
        "Primary key",
        "(key)",
        "\u{201c}key\u{201d}",
        "key\u{200b}word",
        "\u{e9}key",
        "CVV",
        "CVC",
        "cvv2",
        "CVV/CVC",
        "CVV-CVC",
        "cvvcode",
        "Security code",
        "SECURITY CODE",
        "security_code",
        "securityCode",
        "Card security code",
        "Recovery code",
        "recovery-code",
        "Backup code",
        "Verification code",
        "Enter your verification code",
        "Verification Code:",
        "2-step verification code",
        "2FA",
        "2FA code",
        "my2fa",
        "2 fa",
        "OTP",
        "otp1",
        "OTP code",
        "otpCode",
        "otpcodes",
        "otpfield",
        "TOTP",
        "MFA",
        "MFA code",
        "mfacode",
        "PIN",
        "Enter PIN",
        "PIN2",
        "pin_pad",
        "pinpad",
        "Pin to taskbar",
        "pinnumber",
        "pininput",
        "Pincode",
        "Secret",
        "Client secret",
        "clientSecret",
        "Secret question",
        "secretpad",
        "Token",
        "Access token",
        "accessToken",
        "Session token",
        "tokennumber",
        "Credential",
        "Credentials",
        "Credential(s)",
        "userCredentials",
        "mot de passe",
        "Mot de passe oubli\u{e9} ?",
        "motdepasse",
        "MotDePasse",
        "contrase\u{f1}a",
        "CONTRASE\u{d1}A",
        "contrasena",
        "senha",
        "Senha atual",
        "wachtwoord",
        "Wachtwoord vergeten",
        "has\u{142}o",
        "HAS\u{141}O",
        "haslo",
        "\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}",
        "\u{41f}\u{410}\u{420}\u{41e}\u{41b}\u{42c}",
        "\u{41d}\u{43e}\u{432}\u{44b}\u{439} \u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}",
        "\u{30d1}\u{30b9}\u{30ef}\u{30fc}\u{30c9}",
        "\u{5bc6}\u{7801}",
        "\u{5bc6}\u{78bc}",
        "\u{8bf7}\u{8f93}\u{5165}\u{5bc6}\u{7801}",
        "\u{be44}\u{bc00}\u{bc88}\u{d638}",
        "\u{6697}\u{8a3c}\u{756a}\u{53f7}",
    ];

    /// Labels withheld by plain substring matching of the long words,
    /// also where a stricter word rule would read them.
    const SECRET_SUBSTRING_LABELS: &[&str] = &[
        "Tokenizer",
        "Tokens",
        "Max tokens",
        "accesstoken",
        "Secretary",
        "Secrets",
        "topsecret",
        "clientsecret",
        "pass word",
        "apikeys",
        "myapikey",
        "pass phrase",
    ];

    /// Labels that stay readable: no secret word, or one only as part of a
    /// longer word.
    const READABLE_LABELS: &[&str] = &[
        "",
        "Name",
        "Username",
        "Email address",
        "Search",
        "Subject",
        "Message body",
        "Phone number",
        "Card number",
        "Credit card number",
        "SSN",
        "IBAN",
        "Seed phrase",
        "Recovery phrase",
        "Mnemonic",
        "One-time code",
        "Code",
        "Promo code",
        "Postal code",
        "Zip code",
        "QR code",
        "Source code",
        "Country code",
        "Recovery codes",
        "securitycode",
        "Keyboard",
        "Keyboard shortcut",
        "Hotkey",
        "Monkey",
        "Keynote",
        "Keyword",
        "keypad",
        "keycode",
        "Keychain",
        "KEYNAME",
        "Pinned",
        "Spin",
        "Spinner",
        "Pinterest",
        "Opinion",
        "Answer",
        "Security question",
        "Pass",
        "Passkey",
        "Passport number",
        "Compass",
        "twofa",
        "12 fa",
        "otpvalue",
        "OTPs",
        "mycredentials",
        "Sicherheitsschl\u{fc}ssel",
        "Code de s\u{e9}curit\u{e9}",
        "Clave",
        "\u{15e}ifre",
        "\u{41a}\u{43b}\u{44e}\u{447}",
        "\u{9a8c}\u{8bc1}\u{7801}",
        "\u{5e1}\u{5d9}\u{5e1}\u{5de}\u{5d4}",
    ];

    #[test]
    fn secret_label_rule() {
        for label in SECRET_LABELS.iter().chain(SECRET_SUBSTRING_LABELS) {
            assert!(looks_secret(label), "should withhold: {label:?}");
        }
        for label in READABLE_LABELS {
            assert!(!looks_secret(label), "should read: {label:?}");
        }
    }

    fn unnamed_entry() -> NodeFacts {
        let mut entry = facts(Role::Entry, &[state::EDITABLE, state::FOCUSABLE]);
        entry.text_iface = true;
        entry.editable_text_iface = true;
        entry
    }

    #[test]
    fn labelled_by_names_redact_like_the_own_name() {
        let mut entry = unnamed_entry();
        assert!(wants_labels(&entry), "an unnamed field asks for its labels");
        assert_eq!(value_policy(&entry), ValuePolicy::Read);

        entry.labels = vec!["Security code:".into()];
        assert_eq!(value_policy(&entry), ValuePolicy::Redacted);
        assert_eq!(value_policy_in(&entry, Taint::None), ValuePolicy::Redacted);
        // Descendant taint and the ancestor rule follow, as for a secret name.
        assert_eq!(child_taint(Taint::None, &entry), Taint::Secret);
        let panel = facts(Role::Panel, &[]);
        assert_eq!(
            inherited_taint(&[Some(panel.clone()), Some(entry.clone())], true),
            Taint::Secret
        );

        entry.labels = vec!["City".into()];
        assert_eq!(value_policy(&entry), ValuePolicy::Read);
        assert_eq!(child_taint(Taint::None, &entry), Taint::None);

        // Several labels: one secret one is enough.
        entry.labels = vec!["Card".into(), "CVV".into(), "Expiry".into()];
        assert_eq!(value_policy(&entry), ValuePolicy::Redacted);
        entry.labels = vec!["Street".into(), "City".into()];
        assert_eq!(value_policy(&entry), ValuePolicy::Read);

        // Same answer as the same text in the field's own name.
        for label in ["Password", "PIN", "API key", "Name", ""] {
            let mut by_label = unnamed_entry();
            by_label.labels = vec![label.to_string()];
            let mut by_name = unnamed_entry();
            by_name.name = label.to_string();
            assert_eq!(value_policy(&by_label), value_policy(&by_name), "{label:?}");
        }
    }

    #[test]
    fn labels_only_matter_where_the_own_name_could_redact() {
        // Not editable and not text-like: a label changes nothing, so it is
        // never asked for.
        let mut pin = facts(Role::Button, &[]);
        pin.n_actions = 1;
        assert!(!wants_labels(&pin));
        pin.labels = vec!["PIN".into()];
        assert_eq!(value_policy(&pin), ValuePolicy::Skip);
        let mut slider = facts(Role::Slider, &[]);
        slider.value_iface = true;
        assert!(!wants_labels(&slider));
        slider.labels = vec!["Secret level".into()];
        assert_eq!(value_policy(&slider), ValuePolicy::Read);
        let mut label = facts(Role::Label, &[]);
        label.text_iface = true;
        assert!(!wants_labels(&label));

        // Already redacted by the own name, description or role, or nothing
        // to read: the labels are not needed.
        let mut named = unnamed_entry();
        named.name = "Password".into();
        assert!(!wants_labels(&named));
        assert_eq!(value_policy(&named), ValuePolicy::Redacted);
        let mut described = unnamed_entry();
        described.description = "Your API key".into();
        assert!(!wants_labels(&described));
        assert!(!wants_labels(&facts(
            Role::PasswordText,
            &[state::EDITABLE]
        )));
        let mut term = facts(Role::Terminal, &[state::EDITABLE]);
        term.text_iface = true;
        assert!(!wants_labels(&term));
        // An editable panel without Text or Value interface has no value.
        assert!(!wants_labels(&facts(Role::Panel, &[state::EDITABLE])));
    }

    #[test]
    fn limits_default_and_clamp() {
        assert_eq!(clamp_limits(None, None), (300, 32));
        assert_eq!(clamp_limits(Some(0), Some(0)), (1, 1));
        assert_eq!(clamp_limits(Some(50_000), Some(500)), (2000, 64));
        assert_eq!(clamp_limits(Some(42), Some(7)), (42, 7));
    }

    #[test]
    fn find_limits_clamp_deadline() {
        assert_eq!(
            find_limits(None),
            FindLimits {
                walk_from_start: None,
                command: Duration::from_secs(10)
            }
        );
        let l = find_limits(Some(750));
        assert_eq!(l.walk_from_start, Some(Duration::from_millis(750)));
        assert_eq!(l.command, Duration::from_millis(2750));
        assert_eq!(
            find_limits(Some(0)).walk_from_start,
            Some(Duration::from_millis(100))
        );
        assert_eq!(find_limits(Some(1)).command, Duration::from_millis(2100));
        assert_eq!(
            find_limits(Some(u64::MAX)).command,
            Duration::from_millis(7000)
        );
    }

    #[test]
    fn skeleton_lists_containers_instead_of_interactive() {
        let mut button = facts(Role::Button, &[]);
        button.n_actions = 1;
        let panel = facts(Role::Panel, &[]);
        assert!(listed(&button, 0, false, None, None, false, Taint::None));
        assert!(!listed(&panel, 3, false, None, None, false, Taint::None));
        assert!(!listed(&button, 0, true, None, None, false, Taint::None));
        assert!(listed(&panel, 3, true, None, None, false, Taint::None));
        assert!(listed(&button, 1, true, None, None, false, Taint::None));
        assert!(!listed(&panel, 0, true, None, None, true, Taint::None));
    }

    #[test]
    fn truncation_reason_nodes() {
        let mut b = Budget::new(2, 32);
        assert!(b.admit_node());
        assert!(b.admit_node());
        assert!(!b.admit_node());
        assert_eq!(b.reason, Some(TruncatedReason::Nodes));
        assert_eq!(b.seen, 2);
    }

    #[test]
    fn truncation_reason_depth() {
        let mut b = Budget::new(100, 2);
        assert!(b.admit_children(0, 3));
        assert!(b.admit_children(1, 3));
        assert!(!b.admit_children(2, 3));
        assert_eq!(b.reason, Some(TruncatedReason::Depth));
        // A leaf at the depth limit is not a truncation.
        let mut b = Budget::new(100, 2);
        assert!(!b.admit_children(2, 0));
        assert!(!b.truncated());
    }

    #[test]
    fn truncation_first_reason_wins() {
        let mut b = Budget::new(100, 1);
        assert!(!b.admit_children(1, 1));
        b.deadline();
        b.dropped_children();
        assert_eq!(b.reason, Some(TruncatedReason::Depth));
        let mut b = Budget::new(100, 10);
        b.deadline();
        assert_eq!(b.reason, Some(TruncatedReason::Deadline));
    }

    #[test]
    fn interactive_filter() {
        let mut button = facts(Role::Button, &[]);
        button.n_actions = 1;
        assert!(is_interactive(&button));
        assert!(is_interactive(&facts(Role::Entry, &[state::EDITABLE])));
        assert!(is_interactive(&facts(Role::Panel, &[state::FOCUSABLE])));
        assert!(is_interactive(&facts(Role::ListItem, &[state::SELECTABLE])));
        assert!(!is_interactive(&facts(Role::Label, &[state::SHOWING])));
        assert!(!is_interactive(&facts(Role::Panel, &[])));
    }

    #[test]
    fn filter_role_replaces_interactive_and_title_matches_name_or_description() {
        let mut label = facts(Role::Label, &[]);
        label.name = "Status: Ready".into();
        assert!(!matches_filter(&label, None, None, false, Taint::None));
        assert!(matches_filter(&label, None, None, true, Taint::None));
        assert!(matches_filter(
            &label,
            Some("AXStaticText"),
            None,
            false,
            Taint::None
        ));
        assert!(matches_filter(
            &label,
            Some("label"),
            Some("ready"),
            false,
            Taint::None
        ));
        assert!(!matches_filter(
            &label,
            Some("AXButton"),
            None,
            true,
            Taint::None
        ));

        let mut button = facts(Role::Button, &[]);
        button.n_actions = 1;
        button.description = "Saves the document".into();
        assert!(matches_filter(
            &button,
            None,
            Some("SAVES"),
            false,
            Taint::None
        ));
        assert!(!matches_filter(
            &button,
            None,
            Some("open"),
            false,
            Taint::None
        ));
        assert!(matches_filter(
            &button,
            Some("  "),
            Some(" "),
            false,
            Taint::None
        ));
    }

    #[test]
    fn password_and_terminal_redaction() {
        let mut pw = facts(Role::PasswordText, &[state::EDITABLE]);
        pw.text_iface = true;
        assert_eq!(value_policy(&pw), ValuePolicy::Redacted);
        // Even without Text interface a password role is redacted, never read.
        assert_eq!(
            value_policy(&facts(Role::PasswordText, &[])),
            ValuePolicy::Redacted
        );

        let mut term = facts(Role::Terminal, &[state::EDITABLE]);
        term.text_iface = true;
        term.editable_text_iface = true;
        assert_eq!(value_policy(&term), ValuePolicy::Skip);

        let mut labelled = facts(Role::Entry, &[state::EDITABLE]);
        labelled.text_iface = true;
        labelled.name = "Password".into();
        assert_eq!(value_policy(&labelled), ValuePolicy::Redacted);
        labelled.name = "Enter PIN".into();
        assert_eq!(value_policy(&labelled), ValuePolicy::Redacted);
        labelled.name = String::new();
        labelled.description = "Your API key".into();
        assert_eq!(value_policy(&labelled), ValuePolicy::Redacted);

        let mut entry = facts(Role::Entry, &[state::EDITABLE]);
        entry.text_iface = true;
        entry.name = "Name".into();
        assert_eq!(value_policy(&entry), ValuePolicy::Read);

        // A non-editable "Pin tab" button has nothing to read anyway.
        let mut pin = facts(Role::Button, &[]);
        pin.name = "Pin tab".into();
        assert_eq!(value_policy(&pin), ValuePolicy::Skip);

        let mut slider = facts(Role::Slider, &[]);
        slider.value_iface = true;
        assert_eq!(value_policy(&slider), ValuePolicy::Read);

        // Static text with a Text interface is not read (its name carries it).
        let mut label = facts(Role::Label, &[]);
        label.text_iface = true;
        assert_eq!(value_policy(&label), ValuePolicy::Skip);
    }

    #[test]
    fn taint_flows_to_descendants() {
        let pw = facts(Role::PasswordText, &[state::EDITABLE]);
        let term = facts(Role::Terminal, &[]);
        let mut child_text = facts(Role::Label, &[]);
        child_text.text_iface = true;
        let mut child_entry = facts(Role::Entry, &[state::EDITABLE]);
        child_entry.text_iface = true;
        let plain = facts(Role::Panel, &[]);

        assert_eq!(child_taint(Taint::None, &pw), Taint::Secret);
        assert_eq!(child_taint(Taint::None, &term), Taint::Terminal);
        assert_eq!(child_taint(Taint::None, &plain), Taint::None);
        // Sticky: a panel inside a secret stays secret.
        assert_eq!(child_taint(Taint::Secret, &plain), Taint::Secret);
        assert_eq!(child_taint(Taint::Terminal, &pw), Taint::Terminal);

        assert_eq!(
            value_policy_in(&child_text, Taint::Secret),
            ValuePolicy::Redacted
        );
        assert_eq!(
            value_policy_in(&child_entry, Taint::Secret),
            ValuePolicy::Redacted
        );
        assert_eq!(value_policy_in(&plain, Taint::Secret), ValuePolicy::Skip);
        assert_eq!(
            value_policy_in(&child_entry, Taint::Terminal),
            ValuePolicy::Skip
        );
        assert_eq!(
            value_policy_in(&child_entry, Taint::None),
            ValuePolicy::Read
        );
        assert_eq!(name_in("$ ls -la", Taint::Terminal), "");
        assert_eq!(name_in("OK", Taint::Secret), "OK");
        // No probing terminal content through title_contains.
        let mut line = facts(Role::Label, &[]);
        line.name = "password: hunter2".into();
        assert!(matches_filter(
            &line,
            None,
            Some("hunter2"),
            true,
            Taint::None
        ));
        assert!(!matches_filter(
            &line,
            None,
            Some("hunter2"),
            true,
            Taint::Terminal
        ));
    }

    #[test]
    fn inherited_taint_from_ancestors_like_the_walk() {
        let panel = facts(Role::Panel, &[]);
        let term = facts(Role::Terminal, &[]);
        let pw = facts(Role::PasswordText, &[]);
        let mut labelled = facts(Role::Entry, &[state::EDITABLE]);
        labelled.text_iface = true;
        labelled.name = "API token".into();
        let ok = |f: &NodeFacts| Some(f.clone());
        // Window first, element's parent last.
        assert_eq!(inherited_taint(&[], true), Taint::None);
        assert_eq!(
            inherited_taint(&[ok(&panel), ok(&panel)], true),
            Taint::None
        );
        assert_eq!(inherited_taint(&[ok(&panel), ok(&pw)], true), Taint::Secret);
        assert_eq!(
            inherited_taint(&[ok(&term), ok(&panel)], true),
            Taint::Terminal
        );
        // A secret-labelled editable ancestor taints like in the walk.
        assert_eq!(
            inherited_taint(&[ok(&panel), ok(&labelled), ok(&panel)], true),
            Taint::Secret
        );
        // The outermost taint wins, as in the walk.
        assert_eq!(inherited_taint(&[ok(&pw), ok(&term)], true), Taint::Secret);
        assert_eq!(
            inherited_taint(&[ok(&panel), ok(&labelled), ok(&term)], true),
            child_taint(
                child_taint(child_taint(Taint::None, &panel), &labelled),
                &term
            )
        );
        // A read error or a chain that did not reach the window: strictest.
        assert_eq!(inherited_taint(&[ok(&panel), None], true), Taint::Terminal);
        assert_eq!(inherited_taint(&[None, ok(&panel)], true), Taint::Terminal);
        assert_eq!(inherited_taint(&[ok(&panel)], false), Taint::Terminal);
        assert_eq!(inherited_taint(&[], false), Taint::Terminal);
    }

    #[test]
    fn child_list_completeness() {
        // (ChildCount, slots, refs read on the root's bus)
        assert!(child_list_complete(Some(3), 10, 3));
        assert!(child_list_complete(Some(3), 2, 2)); // the budget cut it: truncated, not missed
        assert!(child_list_complete(Some(2), 10, 3)); // grew since ChildCount
        assert!(!child_list_complete(Some(3), 10, 2)); // short reply, null ref or failed read
        assert!(!child_list_complete(None, 10, 0)); // ChildCount unreadable
        assert!(child_list_complete(Some(0), 10, 0));
        assert!(child_list_complete(Some(-1), 10, 0));
    }

    #[test]
    fn secret_label_needs_the_description_only_for_text_like_nodes() {
        let mut entry = facts(Role::Entry, &[]);
        entry.text_iface = true;
        assert!(label_can_redact(&entry));
        assert!(label_can_redact(&facts(Role::Panel, &[state::EDITABLE])));
        let mut panel = facts(Role::Panel, &[]);
        panel.editable_text_iface = true;
        assert!(label_can_redact(&panel));
        assert!(!label_can_redact(&facts(Role::Button, &[])));
        assert!(!label_can_redact(&facts(Role::Slider, &[])));
    }

    #[test]
    fn labels_are_capped_on_a_char_boundary() {
        assert_eq!(cap_label("Save".into()), "Save");
        let exact = "x".repeat(MAX_LABEL_BYTES);
        assert_eq!(cap_label(exact.clone()), exact);
        let long = cap_label("x".repeat(MAX_LABEL_BYTES + 1));
        assert_eq!(long.len(), MAX_LABEL_BYTES);
        assert!(long.ends_with(LABEL_CUT_MARKER));
        // A multi-byte char across the cut is dropped whole.
        let wide = cap_label(format!(
            "{}\u{20ac}\u{20ac}",
            "x".repeat(MAX_LABEL_BYTES - 4)
        ));
        assert!(wide.len() <= MAX_LABEL_BYTES);
        assert!(wide.ends_with(LABEL_CUT_MARKER));
        assert!(!wide.contains('\u{fffd}'));
        // Capping is deterministic, so find output and a later expect agree.
        let huge = "\u{e9}".repeat(10_000);
        assert_eq!(cap_label(huge.clone()), cap_label(huge));
    }

    #[test]
    fn preview_cleans_and_caps() {
        assert_eq!(preview("  \u{fffc} "), None);
        assert_eq!(preview(" a\u{fffc}b "), Some("ab".into()));
        let long = "x".repeat(250);
        let p = preview(&long).unwrap();
        assert_eq!(p.chars().count(), VALUE_PREVIEW_CHARS + 3);
        assert!(p.ends_with("..."));
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(0.5), "0.5");
    }

    #[test]
    fn clip_to_nearest_scroll_container() {
        let frame = Rect::new(0, 0, 800, 600);
        // Title bar / toolbar take the top 100 px; the list scrolls below.
        let pane = Rect::new(0, 100, 800, 500);
        let scrolled_out = Rect::new(10, 40, 300, 24); // inside the window, above the pane
        let inside = Rect::new(10, 140, 300, 24);
        let clip = child_clip(None, Some(pane));
        assert!(!keep_visible(Some(scrolled_out), clip, Some(frame), false));
        assert!(keep_visible(Some(inside), clip, Some(frame), false));
        assert!(keep_visible(Some(scrolled_out), clip, Some(frame), true));
        assert!(keep_visible(Some(inside), clip, Some(frame), true));
        // No scroll container: the window frame clips.
        assert!(keep_visible(Some(scrolled_out), None, Some(frame), false));
        assert!(!keep_visible(
            Some(Rect::new(10, -40, 50, 20)),
            None,
            Some(frame),
            false
        ));
        // No extents or no clip at all: keep.
        assert!(keep_visible(None, clip, Some(frame), false));
        assert!(keep_visible(Some(scrolled_out), None, None, false));
        // Partly visible stays.
        assert!(keep_visible(
            Some(Rect::new(10, 90, 300, 24)),
            clip,
            Some(frame),
            false
        ));
    }

    #[test]
    fn nested_clips_intersect() {
        // A GtkListBox reports its full content height; the viewport around it clips.
        let viewport = Rect::new(0, 100, 800, 500);
        let listbox = Rect::new(0, -900, 800, 3000);
        let clip = child_clip(child_clip(None, Some(viewport)), Some(listbox));
        assert_eq!(clip, Some(viewport));
        assert!(!keep_visible(
            Some(Rect::new(0, 700, 800, 24)),
            clip,
            None,
            false
        ));
        // Disjoint containers hide everything.
        let clip = child_clip(Some(viewport), Some(Rect::new(0, 0, 10, 10)));
        assert!(!keep_visible(
            Some(Rect::new(0, 0, 5, 5)),
            clip,
            None,
            false
        ));
        assert_eq!(intersect(&viewport, &Rect::new(900, 0, 10, 10)), None);
    }

    #[test]
    fn skeleton_detection() {
        assert!(is_skeleton(&[]));
        assert!(is_skeleton(&[Role::Panel, Role::DocumentWeb]));
        assert!(!is_skeleton(&[Role::Panel, Role::Button]));
        assert!(!is_skeleton(&[Role::Panel; 9]));
    }
}
