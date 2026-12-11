# cu-atspi

Shared Rust library that gives the [claude-desktop-extra](https://github.com/patrickjaja/claude-desktop-extra) Computer Use bridges (`x11-bridge`, `kwin-portal-bridge`, `gnome-portal-bridge`, `wlroots-bridge`) access to app controls through the desktop accessibility bus (AT-SPI): read a window's buttons, fields and menus (role, name, states, value, position) and act on them (press, focus, set text).

It is a library. Each bridge wraps it in four subcommands (`ax-enable`, `ax-restore`, `ax-find`, `ax-action`) and an `atspi` key in `doctor`. Bridges print the results below as JSON.

## Use from a bridge

```toml
[dependencies]
cu-atspi = { git = "https://github.com/patrickjaja/cu-atspi", rev = "<pinned rev>" }
```

```rust
// async (bridge already runs tokio: kwin, gnome)
pub async fn doctor() -> AtspiDoctor;
pub async fn enable(holder_pid: u32) -> Result<Outcome<EnableResult>>;
pub async fn restore(holder_pid: u32) -> Result<Outcome<RestoreResult>>;
pub async fn find(req: &FindRequest) -> Result<Outcome<FindResult>>;
pub async fn action(element_ref: &str, action: &Action, scope: &str) -> Result<Outcome<ActionResult>>;

pub async fn act(req: &ActionRequest) -> Result<Outcome<ActionResult>>;  // action() for a parsed request

// blocking (x11, wlroots): same functions in cu_atspi::blocking.
// Each call runs on its own thread with a current-thread tokio runtime,
// so it is also safe to call from inside a runtime.
pub fn blocking::doctor() -> AtspiDoctor;
pub fn blocking::enable(holder_pid: u32) -> Result<Outcome<EnableResult>>;
pub fn blocking::restore(holder_pid: u32) -> Result<Outcome<RestoreResult>>;
pub fn blocking::find(req: &FindRequest) -> Result<Outcome<FindResult>>;
pub fn blocking::action(element_ref: &str, action: &Action, scope: &str) -> Result<Outcome<ActionResult>>;
pub fn blocking::act(req: &ActionRequest) -> Result<Outcome<ActionResult>>;

// No D-Bus, no session:
pub fn features() -> &'static [&'static str];  // the `ax-features` list of this build
pub fn features_json() -> String;              // {"ax_features":[...]}
```

- `Ok(Outcome::Ok(v))`: print `v`, exit 0.
- `Ok(Outcome::Unavailable(u))`: print `{"unavailable": "<reason>", "hint": "..."}`, exit 0. The caller passes it to the model.
- `Err(e)`: unexpected runtime failure. Message on stderr, exit 1 (contract v1).

Request types (all fields optional, `Default` + serde):

```rust
pub struct WindowHint {
    pub id: Option<String>,          // echoed into the result
    pub output: Option<String>,      // echoed into the result
    pub pid: Option<u32>,            // X11 _NET_WM_PID, KWin pid, sway/Hyprland IPC
    pub app_id: Option<String>,      // Wayland app id / desktop file name
    pub wm_class: Option<String>,    // WM_CLASS / KWin resourceClass
    pub title: Option<String>,
    pub rect_screen_logical: Option<Rect>,         // decorated window rect, global logical px
    pub client_rect_screen_logical: Option<Rect>,  // client rect when known (KWin clientGeometry)
    pub x11: bool,                                 // AT-SPI SCREEN coords are global
}

pub struct FindRequest {
    pub window: WindowHint,
    pub role: Option<String>,           // "AXButton", "button", "push button", "push_button"
    pub title_contains: Option<String>, // name or description, case-insensitive
    pub all: bool,                      // --all: not only interactive elements
    pub include_hidden: bool,           // also walk elements that are not `showing`
    pub max_nodes: Option<usize>,       // default 300, max 2000
    pub max_depth: Option<u32>,         // default 32, max 64
    pub window_ref: Option<String>,     // --window-ref: `window.ref` of an earlier find
    pub deadline_ms: Option<u64>,       // --deadline-ms: 100..=5000
    pub root_ref: Option<String>,       // --root-ref (with root_scope)
    pub root_scope: Option<String>,     // --scope of the find that listed root_ref
    pub skeleton: bool,                 // --skeleton: containers only, with child_count
}

pub enum Action {
    Click, Focus, SetText(String),
    Ensure(plan::Goal),                 // Checked | Unchecked | Expanded | Collapsed | Selected
    ScrollTo,
    SetValue(f64),
}

pub struct ActionRequest {
    pub element_ref: String,
    pub scope: String,
    pub action: Action,
    pub expect: Option<Expect>,         // --expect-json: { role, name, accessible_id }
    pub x11: bool,                      // the bridge's session is X11 (else Wayland)
}
```

Bridges read the text for `SetText` from stdin, never from argv (argv is visible in `ps`).

`holder_pid` is a long-lived process that needs accessibility on (the Claude main process), not the short-lived bridge process. `scope` is the opaque string `find` returned; the bridge passes it through as `--scope <s>`.

Deadlines: `find` 10 s (`deadline_ms` + 2 s with `--deadline-ms`), `action` 8 s, `enable`/`restore` 8 s, `doctor` 5 s (whole operation). Real D-Bus concurrency is bounded by a 32-permit semaphore per operation.

### Shared CLI flags (cargo feature `clap`)

```toml
cu-atspi = { git = "...", rev = "...", features = ["clap"] }
```

`cu_atspi::cli` has the clap `Args` structs for the flags every bridge shares. A bridge flattens them and keeps its own window selector:

```rust
#[derive(clap::Subcommand)]
enum Command {
    AxFind {
        #[arg(long)]
        window: String,                              // bridge-specific
        #[command(flatten)]
        ax: cu_atspi::cli::AxFindFlags,
    },
    AxAction {
        #[command(flatten)]
        ax: cu_atspi::cli::AxActionFlags,
    },
    AxFeatures,
}

// ax-find: resolve --window to a WindowHint from the bridge's own window list, then
let out = cu_atspi::blocking::find(&ax.request(hint))?;
// ax-action: stdin is read (or not) by the crate; RequestError::Usage exits 2, Io exits 1
let req = ax.request(std::io::stdin().lock())?;
let out = cu_atspi::blocking::act(&req)?;
// ax-features: no D-Bus, no session, no flags
println!("{}", cu_atspi::features_json());
```

`--action` values are parsed by the crate (`ActionKind`); an unknown value is a clap usage error (exit 2).

### Bridge CLI surface

All four bridges (x11, wlroots, kwin, gnome) expose the same optional commands:

```
<bridge> ax-enable  --holder-pid <pid>
<bridge> ax-restore --holder-pid <pid>
<bridge> ax-find    --window <id> [--role R] [--title-contains T] [--all] [--include-hidden] [--max-nodes N] [--max-depth N]
                    [--window-ref REF] [--deadline-ms N] [--root-ref REF --scope S] [--skeleton]
<bridge> ax-action  --scope <scope> --ref <ref> --action <action> [--expect-json]
                    # <action>: click focus set-text ensure-checked ensure-unchecked ensure-expanded
                    #           ensure-collapsed ensure-selected scroll-to set-value (needs --expect-json)
                    # set-text: text on stdin; with --expect-json stdin is one JSON object
<bridge> ax-features                                                               # {"ax_features":[...]}
```

`ax-features` lists what this build implements; `doctor.atspi.features` carries the same list. Current list:

| feature | gates |
|---|---|
| `find.v1` | `ax-find` with the flags above and the baseline output |
| `action.click` | `ax-action --action click` |
| `action.focus` | `ax-action --action focus` |
| `action.set_text` | `ax-action --action set-text`, text on stdin |
| `find.identity` | element fields `accessible_id`, `depth`, `parent_index`, `path`, `unique` |
| `action.expect` | `ax-action --expect-json`; `delivery` on every `ax-action` answer; reason `element_changed` |
| `find.window_ref` | `ax-find --window-ref <ref>`; result key `window_ref_used` |
| `find.deadline` | `ax-find --deadline-ms <n>` |
| `find.root` | `ax-find --root-ref <ref> --scope <scope>`; result key `root_ref` |
| `find.skeleton` | `ax-find --skeleton`; element field `child_count` |
| `action.ensure` | `ensure-checked`, `ensure-unchecked`, `ensure-expanded`, `ensure-collapsed`, `ensure-selected`; result key `already`; `post.expanded`, `post.selected`; reasons `unsupported_action`, `requires_input` |
| `action.scroll_to` | `--action scroll-to`; reason `unsupported_action` |
| `action.set_value` | `--action set-value` (number in `--expect-json`); reasons `unsupported_action`, `value_out_of_range` |

The gnome bridge also accepts `--app-id <id> [--title <t>]` on `ax-find` in place of `--window`. Unavailable results print JSON and exit 0; bad usage (including invalid UTF-8 on the set-text stdin) exits 2.

## JSON shapes

`doctor.atspi` (never fails, never activates the a11y bus):

```json
{"bus": true, "is_enabled": false, "screen_reader": false, "features": ["find.v1", "..."]}
{"bus": true, "is_enabled": true, "screen_reader": false, "lease_holders": 2, "features": ["..."]}
{"bus": true, "is_enabled": false, "screen_reader": false, "lease_holders": 0, "restored_stale_lease": true, "features": ["..."]}
{"bus": false, "is_enabled": false, "screen_reader": false, "error": "session bus: ...", "features": ["..."]}
```

`ax-enable --holder-pid <pid>`:

```json
{"previous": false, "changed": true, "screen_reader": false, "holders": 1}
{"previous": false, "changed": false, "screen_reader": false, "reason": "joined", "holders": 2}
{"previous": true, "changed": false, "screen_reader": false, "reason": "already_enabled", "holders": 0}
{"previous": false, "changed": false, "screen_reader": true, "reason": "screen_reader_active", "holders": 0}
```

`ax-restore --holder-pid <pid>` (always call it for a holder that called `ax-enable`; it is a no-op when there is nothing of ours):

```json
{"restored": true, "is_enabled": false, "holders_left": 0}
{"restored": false, "is_enabled": true, "reason": "other_holders", "holders_left": 1}
{"restored": false, "is_enabled": true, "reason": "nothing_to_restore", "holders_left": 0}
{"restored": false, "is_enabled": false, "reason": "not_ours", "holders_left": 0}
{"restored": false, "is_enabled": true, "reason": "screen_reader_active", "holders_left": 0}
```

`ax-find`:

```json
{
  "app": {"name": "mousepad", "pid": 4242, "toolkit": "GTK"},
  "matched_by": "pid",
  "scope": "v1|:1.42|/org/a11y/atspi/accessible/1|4242",
  "window": {"id": "0x3a00007", "title": "Untitled 1 - Mousepad",
             "ref": ":1.42/org/a11y/atspi/accessible/1",
             "rect_screen": {"x": 100, "y": 50, "width": 800, "height": 600},
             "frame_class": "x11_global"},
  "coords": "screen",
  "elements": [
    {"index": 1, "ref": ":1.42/org/a11y/atspi/accessible/2", "role": "push button",
     "ax_role": "AXButton", "name": "Save", "actions": ["click"],
     "rect_window": {"x": 0, "y": 0, "width": 80, "height": 30},
     "rect_screen": {"x": 100, "y": 50, "width": 80, "height": 30},
     "accessible_id": "save", "depth": 1, "parent_index": null, "path": [0], "unique": null},
    {"index": 3, "ref": ":1.42/org/a11y/atspi/accessible/4", "role": "entry",
     "ax_role": "AXTextField", "name": "Name", "states": ["focused", "editable"],
     "actions": ["activate"], "value": "draft",
     "accessible_id": null, "depth": 2, "parent_index": null, "path": [1, 0], "unique": null},
    {"index": 4, "ref": ":1.42/org/a11y/atspi/accessible/5", "role": "password text",
     "ax_role": "AXSecureTextField", "name": "Password", "states": ["editable"],
     "value_redacted": true,
     "accessible_id": null, "depth": 2, "parent_index": null, "path": [1, 1], "unique": null}
  ],
  "truncated": true,
  "truncated_reason": "nodes",
  "total_seen": 300
}
```

- `index` is the element's BFS position in the window walk (window frame = 0), stable for an unchanged tree.
- `ref` is `<bus name><object path>`; pass it to `ax-action`.
- `role` is the AT-SPI role name, `ax_role` the AX-style name. Show them as `AXButton (push button)`; the role filter accepts either.
- `states` lists only `focused checked indeterminate pressed selected expanded collapsed editable read_only multi_line required invalid_entry has_popup modal active`, plus `disabled` and `hidden`.
- `rect_window` is informational when `coords` is `"window_only"`: on XWayland it is in X11 physical px, and it counts from the frame (GTK) or from the client area (Qt), so do not compute click points from it there.
- Unless `include_hidden` is set, only `showing` elements are returned, and elements that lie fully outside their nearest scrolling ancestor (scroll pane, viewport, list, tree, table, document; nested ones intersected) are dropped, falling back to the window frame. Rows scrolled out of view still report `showing`, so this is what removes them.
- `coords` is `"screen"` when the frame mapping is known (then `rect_screen` is set) and `"window_only"` otherwise (`rect_window` only, relative to the window frame).
- `truncated_reason`: `nodes`, `depth` or `deadline` (5 s, or `--deadline-ms`); absent when not truncated.
- `matched_by`: `pid`, `app_id` or `name`. `app_id`/`name` while the hint carried a pid means no accessible app had that pid (Flatpak proxy, helper process); treat it with suspicion.
- `scope`: opaque, pass unchanged to `ax-action --scope`.
- `window.ref`: the window's `<bus name><object path>`; pass it to a later `ax-find --window-ref` of the same window.
- `accessible_id`: `Accessible.AccessibleId` (the toolkit's developer id); null when missing or empty, and for descendants of a terminal.
- `depth`: levels below the walk root (a direct child of the window frame is 1). `path`: child positions from the walk root down (`path.len() == depth`), as the walk read them; a layout hint, never identity.
- `parent_index`: the `index` of the nearest listed ancestor, null when none is listed.
- `unique`: no other walked node has the same `role`, `name` and `accessible_id` (as printed, after redaction). Counted over every node the walk read, listed or not (including nodes the visibility clip dropped; non-`showing` subtrees only with `include_hidden`). null when the result is `truncated`, or when a node of the walk or a child list could not be read completely (a node's facts or `ChildCount`, a failed indexed child read, a `GetChildren` reply shorter than `ChildCount`, a null child ref, a child on another bus): a twin may have been missed.
- `--deadline-ms <n>` (clamped to 100..=5000) shortens one find for polling: the walk stops `n` ms after the command started (instead of after 5 s) and the command ends within `n + 2000` ms (instead of 10 s). A walk it stops answers `truncated: true`, `truncated_reason: "deadline"` with what it read. Exceeding the command limit is a runtime error (exit 1).
- `--root-ref <ref> --scope <scope>` (each needs the other; clap exits 2 otherwise) walks only below one element. The window is resolved as always; it must be the window `<scope>` names (same bus, window path and app pid), else `out_of_scope`. `<ref>` then gets the `ax-action` checks: same bus (else `out_of_scope`), unchanged peer pid and not gone or `defunct` (else `stale_element`), and a Parent chain of at most 64 steps that reaches the window (else `out_of_scope`). The walk starts at `<ref>` (`index` 0, `depth` 0, `path` [], never listed) with the usual budgets and filters, inheriting the taint of its ancestors exactly as `ax-action` computes it (see Redaction), and clipped only by the window frame, not by scroll containers above the root. `scope` and `window` are the window's; the result adds `root_ref`. A rooted walk never answers `no_tree_exposed`, and `unique` is always null. A malformed `<ref>` or `<scope>` string is a runtime error (exit 1), as in `ax-action`.
- `--skeleton` lists every walked node with at least one child (whatever its role) instead of the interactive filter; each element carries `child_count` (`Accessible.ChildCount`; the walk may have read fewer). It conflicts with `--role`, `--title-contains` and `--all` (clap exits 2) and combines with `--root-ref`, `--max-depth`, `--max-nodes`. `child_count` is absent without `--skeleton`.
- `window_ref_used` (only with `--window-ref`): the app is matched as without the flag; then the ref is the window when it is on that app's bus, a direct child of its root, not `defunct` and `showing`. Otherwise the flag is ignored (`false`) and the window is chosen by title as usual. When the ref is used, the hint has a title and a rect, and the ref window's current accessible title is not that title (whitespace and dashes normalized, case-insensitive), the hint's rect may be another window's: the result is `coords: "window_only"` without `window.rect_screen` and element `rect_screen` (`rect_window` stays), unless on X11 the ref window's global extents match the hint's window or client rect within 2 px.

`ax-action`:

```json
{"ok": true, "action": "click", "method": "action:click", "post": {"focused": false}, "delivery": "sent"}
{"ok": null, "action": "click", "method": "dispatched", "delivery": "sent_unverified"}
{"ok": false, "action": "set_text", "method": "delete_insert", "error": "InsertText failed; the previous text was put back", "post": {"focused": true, "value": "old"}, "delivery": "sent"}
{"ok": true, "action": "set_text", "method": "set_text_contents", "post": {"focused": true, "value": "hello"}, "delivery": "sent"}
{"ok": true, "action": "focus", "method": "grab_focus", "post": {"focused": true, "checked": false}, "delivery": "sent"}
{"ok": true, "action": "ensure_checked", "method": "action:click", "already": false, "post": {"focused": false, "checked": true}, "delivery": "sent"}
{"ok": true, "action": "ensure_checked", "method": "none", "already": true, "post": {"focused": false, "checked": true}, "delivery": "not_sent"}
{"ok": null, "action": "ensure_expanded", "method": "action:activate", "already": false, "error": "the app answered, but the element is not expanded", "post": {"focused": false, "expanded": false}, "delivery": "sent_unverified"}
{"ok": true, "action": "set_value", "method": "set_current_value", "post": {"focused": false, "value": "42"}, "delivery": "sent"}
{"unavailable": "value_out_of_range", "hint": "...", "delivery": "not_sent", "range": {"min": 0.0, "max": 100.0}}
{"unavailable": "element_changed", "hint": "...", "delivery": "not_sent"}
```

`--expect-json`: stdin is exactly one UTF-8 JSON object (whitespace around it allowed), replacing the raw `set-text` stdin (`value` only for `set-value`):

```json
{"expect": {"role": "check box", "name": "Word wrap", "accessible_id": "wrap-toggle"}, "text": "only for set-text", "value": 42.5}
```

`expect` and its three keys are required (`accessible_id` may be null); `text` is required for `set-text` and refused for other actions; `value` (a finite number) is required for `set-value` and refused for other actions. `set-value` without `--expect-json` is a usage error. Unknown or duplicate keys, wrong types, invalid UTF-8 or JSON, a top-level value that is not an object, and trailing data are usage errors (exit 2) before any D-Bus call; the error never quotes the input. After the scope checks the element's role, name and accessible id are read, the ancestors' terminal taint is applied as in `ax-find`, and any difference is `element_changed` with nothing sent.

`delivery` on every `ax-action` answer, result or unavailable:

| `delivery` | meaning |
|---|---|
| `not_sent` | nothing that can change the app was called (every unavailable answer, except `stale_element` raised by the call itself). Safe to retry |
| `sent_unverified` | a call was made and its effect is unknown: no reply within 2 s (`ok: null`, `method: "dispatched"`), the element vanished during the call (`stale_element`), or (`ensure-*`, `set-value`) the read-back does not confirm the goal (`ok: null`, the real `method`, `error` says what the read-back showed, never a value) |
| `sent` | a call was made and the toolkit replied (`ok` true or false); for `ensure-*` and `set-value` the read-back also confirms the goal |

`ensure-*` results always carry `already` (true: the element was already in the goal state, `method: "none"`, nothing sent); other actions never do. `post` adds `expanded` (when the element is expandable or reports expanded / collapsed) and `selected` (when it is selectable) on every action.

`unavailable` reasons:

| reason | meaning |
|---|---|
| `no_atspi_bus` | no session bus, `org.a11y.Bus` neither running nor activatable, or the registry is missing |
| `app_not_found` | no accessible app matched by pid or app id / WM_CLASS, or none of its windows matches the title (hint says whether IsEnabled is off) |
| `ambiguous_window` | several windows of the matched app matched; `candidates` lists their titles (never titles of other apps) |
| `no_tree_exposed` | the app exposes only a window skeleton (Chromium/Electron without `--force-renderer-accessibility`) |
| `stale_element` | the ref no longer resolves, the object is `defunct` or detached from the tree (a null Parent before the window is reached, as GTK 3 leaves a destroyed widget), or the app's pid changed since `find` |
| `out_of_scope` | the ref is not inside the window of the `scope` (other bus, or its Parent chain does not reach the window within 64 steps) |
| `no_action` | no click-like action (`candidates` lists the element's actions) or no focus support |
| `not_editable` | `set_text` on something that is not editable text |
| `element_changed` | `--expect-json`: the element at the ref no longer has that role, name or accessible id |
| `unsupported_action` | `ensure-*`, `scroll-to` or `set-value` has no supported way on this element (wrong kind of element, no fitting action or interface, read-only value) |
| `requires_input` | the goal needs pointer or keyboard input: `ensure-expanded` / `ensure-collapsed` on a Qt combo box outside X11 (its popup is a native window) |
| `value_out_of_range` | `set-value` outside `MinimumValue..=MaximumValue`; `range` gives them. Never clamped |
| `screen_reader_active` | (in `ax-enable`/`ax-restore` as `reason`) a screen reader runs, nothing was changed |

## Behavior

**IsEnabled lease.** at-spi-bus-launcher persists `IsEnabled` into the GSettings key `org.gnome.desktop.interface toolkit-accessibility`, so a value we set outlives us. `enable(holder)` reads IsEnabled and the screen-reader state: a lease of ours exists and IsEnabled is still true -> join it; screen reader active -> change nothing; already enabled without a lease -> change nothing (not ours, never restored); else write the lease, then set `IsEnabled=true`. `restore(holder)` drops the holder (and dead holders) and writes `false` only when no live holder is left, the value is still our `true`, and no screen reader runs. A crash is healed: a lease whose holders are all dead is restored by the next `doctor` (only when the a11y bus is running, since doctor never activates it) or adopted by the next `enable`. If the IsEnabled write fails or times out, the lease is kept, because the write may still land; the next restore or sweep resolves it. Holders are `(pid, start time)` from `/proc/<pid>/stat`, so a reused pid counts as dead. The lease is `$XDG_STATE_HOME/cu-atspi/bus-<hash>/is-enabled-lease.json` (fallback `~/.local/state/cu-atspi/...`), keyed by the session bus address without its `guid` (stable for the systemd user bus, separate for nested or private buses such as dbus-run-session), and is always changed under an exclusive lock on `lease.lock`. `ScreenReaderEnabled` is never written. Restoring writes an explicit `false`: where `toolkit-accessibility` was unset before, it is now set to its default value. Resetting it to "unset" would need the dconf writer protocol or the dconf CLI, which we do not use; the effective value is the same.

**Mid-session toggles by the user are not preserved.** If the user turns accessibility on while we hold the lease, our final restore turns it off again; if the user turns it off, the lease is void and the next `enable` turns it on again. AT-SPI does not report who changed the value, so a user change cannot be told apart from ours.

**Screen reader detection.** Any of: the `ScreenReaderEnabled` property (read only; at-spi2-core 2.62 removed it, a missing property counts as unknown, not off), GNOME's `screen-reader-enabled` through the settings portal (only when the portal already runs), or an `orca`/`odilia` process of the same user in `/proc`.

**Lookup.** App roots from the registry; pid per app through `GetConnectionCredentials` (the dbus-broker a11y bus of at-spi2-core 2.62 rejects `GetConnectionUnixProcessId`), with `GetConnectionUnixProcessId` as fallback. Apps are matched by pid, else by app id / WM_CLASS against the AT-SPI app name; a hint without pid, app id or WM_CLASS matches nothing. Pids are read first and names only for the apps still in question. Windows of the selected apps only: showing toplevels, title exact, then case-insensitive, then unique substring, then the unique window name contained in the WM title (titles compared with whitespace runs collapsed and Unicode dashes folded to `-`); an app matched by pid with exactly one showing window takes that window even when the title differs; a tie is broken by geometry on X11, otherwise `ambiguous_window`. A title that matches no rule is `app_not_found`, never another window. A hint with only a title selects nothing.

**Walk.** BFS from the window frame, 16 nodes in flight, subtrees of non-`showing` nodes skipped unless `include_hidden`. Interactive = has an action, is editable, focusable or selectable. A role filter replaces the interactive filter. Each node costs these D-Bus reads: role, states, name, interfaces, `ChildCount`, `AccessibleId` (one more than before `find.identity`), plus the description for editable and text-like nodes (redaction) or with `title_contains`, `NActions` with the Action interface, and, for an editable or text-like field whose value would be read, `GetRelationSet` and one `Name` read per `labelled-by` target (at most 4; see Redaction). These label reads use no node budget. Children on another bus than the walk root (an embedded socket/plug) are not walked. Name, description and accessible id are capped at 4 KiB each when read (cut on a char boundary, `...` appended), before identity counting and the `--expect-json` comparison.

**Redaction.** `password text` roles and editable or text-like fields whose name, description or `labelled-by` label looks like a secret never have their text read: `value_redacted: true`. A label looks like a secret (case-insensitive) when:
- its ASCII letters and digits, with everything else removed, contain `password`, `passwort`, `passphrase`, `passcode`, `secret`, `apikey`, `token` or `pincode` ("Pass word", "Tokenizer");
- the label contains `passwd`, `kennwort`, `2fa`, `einmalcode`, `contraseña`, `contrasena`, `motdepasse`, `senha`, `wachtwoord`, `hasło`, `haslo`, `пароль`, `パスワード`, `密码`, `密碼`, `비밀번호` or `暗証番号`;
- one of its words is `pin`, `otp`, `mfa`, `cvv`, `cvc`, `totp`, `secret`, `token`, `key`, `keys`, `apikey`, `credential` or `credentials` ("License key", "CVV/CVC", "PIN2"), or a word contains `pin`, `otp`, `mfa`, `cvv`, `cvc`, `totp`, `secret` or `token` directly followed by `code`, `pad`, `number`, `entry`, `field`, `input`, `key` or `phrase` ("PINpad", "otpcode");
- consecutive words read `security code`, `verification code`, `recovery code`, `backup code`, `pass code`, `mot de passe` or `2 fa`.

Words are runs of ASCII letters and digits, split where digits start or end and at camelCase humps (`apiKey`, `APIKey`, `key1`); every other character separates words. So "Keyboard", "Hotkey", "Pinned", "Card number", "Promo code", "Recovery codes" and "One-time code" stay readable. The labels count too: GTK and Qt forms often leave a field's name empty and attach the visible label ("Security code:") through the AT-SPI `labelled-by` relation, so the names of its targets are matched like the field's own name, with the same effect on the field and its descendants. They are read (`GetRelationSet`, then one `Name` read per target, also on another bus name) only for an editable or text-like field whose value would otherwise be read: not under a secret or terminal ancestor, and not when its role, name or description already redacts it. At most 4 targets per field are read, the first ones of the relation set; later ones are not consulted. A relation set or target name that cannot be read counts as no label wherever an unreadable name or description counts as empty (the walk, and the element `ax-action` acts on), so the value stays readable there, while the names that were read still redact; in the ancestor chain of `ax-action` and `--root-ref` it is a failed facts read, the strictest taint, like every other read there. A walk deadline that cuts these reads off drops the whole batch, so no field is listed with its labels unread. The reverse `label-for` relation is not scanned. `terminal` roles: name only. The taint is inherited: descendants of a secret are redacted, descendants of a terminal lose value and name. `set_text` never reads the old text of a secret (so it cannot roll back there). `ax-action` and a `--root-ref` walk take the taint from the element's ancestors up to the window with the walk's own rule (password text, terminal, secret-labelled editable field; the outermost one wins), so `post` and a rooted walk redact like a whole-window walk; a Parent or facts read that fails before the window is reached counts as terminal. Values are capped at 200 characters. Text for `set_text` comes from the caller and is never echoed.

**Frame classification.** X11: SCREEN coordinates are used as global only when the frame lines up with the bridge's window (or client) rect; a toolkit scale the X server does not know (`GDK_SCALE`, `QT_SCALE_FACTOR`) makes them disagree, and the result is `window_only`. Non-X11: the frame's SCREEN extents are compared with the bridge's window rect (and client rect when given) within 2 px: `global_frame` (= decorated rect), `global_client` (= client rect, or inside the decorated rect with plausible border/title-bar gaps and not at the origin), `client_local` (at 0,0 with the client size, or the window size for undecorated windows). Only a unique offset counts; else `unknown` and `coords: "window_only"`.

**Actions.** Each action re-resolves the ref and checks the scope first: same unique bus, same peer pid as at `find`, and a Parent chain (at most 64 steps) that reaches the scoped window. `click`: first of `click`, `press`, `activate`, `jump`, `toggle`, `ShowMenu`, `open` (case-insensitive, by that priority; Qt menu-bar items expose only `ShowMenu`). `focus`: `Component.GrabFocus`. A reply that does not come within 2 s (a modal dialog opened by the action blocks it) is `{"ok": null, "method": "dispatched"}`. The `ax-action` stdin (raw `set-text` text or the `--expect-json` object) is read up to 16 MiB; more is a runtime error (exit 1). `set_text`: `EditableText.SetTextContents`, fallback `DeleteText` + `InsertText` (length in bytes); if the insert fails, the old text is put back when it was readable and the failure is reported in `error`.

**State-changing actions.** A pure planner (`plan::plan`) picks the step from the element's role, states, action names, interfaces, its parent's Selection interface, the toolkit and the session; it is table-tested without a bus.

| `--action` | goal | how |
|---|---|---|
| `ensure-checked` / `ensure-unchecked` | `checked` set and `indeterminate` not / `checked` not set (indeterminate or not; a checked + indeterminate box is acted on) | checkable state or a check box, radio button, toggle button, check or radio menu item role; one `DoAction` (`action:<name>`): `check` / `uncheck` (never the opposite one), else a click-like one. Unchecking a checked radio button or radio menu item is `unsupported_action` |
| `ensure-expanded` / `ensure-collapsed` | `expanded` set / not set | `expandable` or reports `expanded` / `collapsed`; an `expand` / `collapse`, `expand or contract` (GTK 3 cells), `open` / `close` (not on rows, cells or items) or `toggle` (not on a checkable element other than a toggle button) action; else `click` / `press` / `ShowMenu` on a combo box, push or toggle button, menu or menu item (`activate` too on a push or toggle button: GTK 3's expander). Never `activate`, `jump`, `open` or any other name as a fallback on rows, cells or items: those are `unsupported_action`. A Qt combo box off X11 is `requires_input` |
| `ensure-selected` | `selected` set | `selectable`; `Selection.SelectChild` on the parent when the parent (inside the window) has Selection (`select_child`; the index from `GetIndexInParent` is re-checked with the parent's `GetChildAtIndex` first, a mismatch is `stale_element`, nothing sent), else a `select` action, else the button fallback of the row above |
| `scroll-to` | scrolled into view | `Component.ScrollTo(ANYWHERE)` (`scroll_to`), always sent |
| `set-value` | `Value.CurrentValue` = the value | Value interface, not `read_only`; outside `MinimumValue..=MaximumValue` is `value_out_of_range` (unknown range when min >= max: sent as is); a `CurrentValue` property write (`set_current_value`) |

The current state is read first; an `ensure-*` already in its goal sends nothing. After a sent `ensure-*` or `set-value` the state is read back for up to 1.5 s (GTK 3 runs actions from an idle handler, after the reply); `set-value` is verified when `|read - requested| <= max(MinimumIncrement / 2, 1e-9 * max(1, |requested|))`. A D-Bus error reply to one of these calls while the element still exists (an app without `ScrollTo`, a refused write) is `ok: false`, `delivery: "sent"`; error texts are generic and never quote a value or the app's error message. A missing reply (including the connection's own 2 s method timeout), a transport error or a reply of an unexpected type is `ok: null`, `method: "dispatched"`, `delivery: "sent_unverified"`. Names are compared case-insensitively. `post.checked` is the raw `checked` bit.

**No runtime tools.** Everything is raw zbus calls with 2 s timeouts. No `busctl`, `gsettings` or `gdbus`. No atspi-connection: its `p2p` enumeration aborts on one AppArmor-confined peer.

## Linux behavior

| Axis | Behavior |
|---|---|
| X11 (any WM) | full: tree + screen positions + actions |
| KDE Plasma Wayland | full when frame classification succeeds; else `window_only` |
| GNOME Wayland | tree + actions; positions `window_only` |
| wlroots (sway/Hyprland/river/labwc) | tree + actions; positions from sway/Hyprland IPC when the bridge has them, else `window_only` |
| XWayland apps on Wayland | AT-SPI SCREEN coords are real for X clients; classification handles it |
| Background display (Xvfb/headless) | apps there join the same a11y bus if launched with the session env; untested |
| Arch / Fedora / RHEL 9 / Ubuntu 22.04+ / Debian 12 | needs at-spi2-core (pulled in by GTK); absent -> `no_atspi_bus` |
| NixOS | at-spi2-core comes with the GTK closure; bus activation via the user's session |
| AppImage | bridges stay static musl, no new runtime deps; the a11y bus is the host's |
| Flatpak'd target apps | their a11y bus proxy exposes the app tree (pid may be the proxy's; name match is the fallback); works or `no_tree_exposed` |
| Snap / AppArmor-confined peers | no p2p, so one confined peer cannot abort enumeration |
| Screen reader users | nothing is toggled; tree reads still work (the bus is already on) |
| aarch64 | same crate, musl cross-build in CI |
| glibc floor | pure Rust; x11/kwin/wlroots stay static musl, gnome keeps its floor |
| No distro tool dependencies | no busctl/gsettings/gdbus at runtime |

## Development

```bash
cargo fmt && cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features
cargo build --release --target x86_64-unknown-linux-musl
scripts/integration-test.sh   # live test: needs dbus-run-session, at-spi2-core, Xvfb, python3-gi + GTK3
```

The live test runs in a private `dbus-run-session` with its own at-spi-bus-launcher, Xvfb, a temporary `HOME`/`XDG_RUNTIME_DIR` and `GSETTINGS_BACKEND=memory`, so it never touches the host session bus, its `IsEnabled`, or the user's dconf. It checks: find a GTK3 button and entry, password text absent from the output, fields named only through a mnemonic label (`labelled-by`, empty accessible name): a "Security code:" field and the entry anchored in a "Recovery code:" text view are withheld exactly like a field named "Security code" (whole-window walk, `--root-ref` at the text view, under it and at their column, `post` of focus and set-text, set-text through the ancestor chain) while a "City:" field stays readable, click and set_text reach the app, identity fields (`unique` true for a single button, false for two twins, null when truncated; `accessible_id` from ATK), `--expect-json` match and mismatch with `delivery`, `--window-ref` used, ignored for a bogus ref, and still naming the window after a title change, `--skeleton` (containers only, `child_count`), `--root-ref` (descendants only, relative depth, `unique` null, `out_of_scope` for another window's scope, `stale_element` for a gone ref), a destroyed and re-created button (the old ref is `stale_element` with nothing sent, also as a `--root-ref`; the new one has the same accessible id), `--deadline-ms` polling until a button that appears 1 s after start shows up, `ensure-checked` / `ensure-unchecked` on a check button, `ensure-expanded` / `ensure-collapsed` on an expander, `ensure-selected` on a list row (through `SelectChild`), the `already` no-op, `unsupported_action` refusals, `set-value` on a scale with read-back and `value_out_of_range`, `scroll-to` (GTK 3 answers false: no ScrollTo support), stale refs after the app exits, and `IsEnabled` restored exactly once.

## License

MIT, see [LICENSE](LICENSE) and [NOTICE](NOTICE).
