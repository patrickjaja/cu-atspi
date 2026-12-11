//! The five operations: doctor, enable, restore, find, action.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use atspi_common::{RelationType, Role};
use futures_util::StreamExt;
use futures_util::stream;
use tokio::time::Instant;
use zbus::Connection;

use crate::bus::{
    self, A11y, ACCESSIBLE, ACTION, APPLICATION, Ax, COMPONENT, CallError, EDITABLE_TEXT, ObjRef,
    REGISTRY, ROOT_PATH, SELECTION, TEXT, VALUE, WireRef,
};
use crate::edit::{EditOps, set_text_with};
use crate::frame::{FrameMapping, classify_frame};
use crate::identity::{
    IdentityCounts, IdentityKey, accessible_id_in, expect_matches, nearest_listed,
};
use crate::lease::{self, LeaseError, LeaseStore, StatusOps};
use crate::plan::{
    Goal, PlanInput, PlanKind, Step, check_range, checkable, expandable, goal_reached,
    pick_click_action, plan, selectable, value_matches,
};
use crate::request::ActionRequest;
use crate::roles::{States, ax_role, role_from_u32, role_name, state};
use crate::scope::{Scope, ScopeCheck, names_window, reaches_window, same_bus};
use crate::types::*;
use crate::walk::{
    self, Budget, NodeFacts, SKELETON_HINT, Taint, ValuePolicy, child_taint, clamp_limits, name_in,
    value_policy_in,
};
use crate::window::{
    WindowCandidate, WindowChoice, app_name_matches, app_needles, choose_window, is_window_role,
};

/// Futures created at once; the bus semaphore ([`bus::MAX_IN_FLIGHT`]) bounds real calls.
const CONCURRENCY: usize = 16;
const MAX_APPS: usize = 256;
const MAX_APP_CHILDREN: usize = 32;
const MAX_ACTION_NAMES: i32 = 16;
/// Whole-operation deadlines (connect + lookup + walk + details).
const ACTION_DEADLINE: Duration = Duration::from_secs(8);
const DOCTOR_DEADLINE: Duration = Duration::from_secs(5);
const STATUS_DEADLINE: Duration = Duration::from_secs(8);
/// Toolkits (Qt, Chromium) register on the bus asynchronously after IsEnabled flips.
const ENABLE_SETTLE: Duration = Duration::from_millis(250);

fn err(msg: impl Into<String>) -> Error {
    Error(msg.into())
}

fn format_limit(limit: Duration) -> String {
    let ms = limit.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

async fn deadline<T>(
    limit: Duration,
    what: &str,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(limit, fut).await.unwrap_or_else(|_| {
        Err(err(format!(
            "{what} timed out after {}",
            format_limit(limit)
        )))
    })
}

// ---------------------------------------------------------------- IsEnabled status

struct SessionStatus<'a> {
    session: &'a Connection,
}

impl StatusOps for SessionStatus<'_> {
    async fn read(&self) -> std::result::Result<bool, CallError> {
        bus::read_is_enabled(self.session).await
    }
    async fn write(&self, value: bool) -> std::result::Result<(), CallError> {
        bus::write_is_enabled(self.session, value).await
    }
    async fn screen_reader(&self) -> bool {
        bus::screen_reader_signals(Some(self.session), true)
            .await
            .active()
    }
}

fn lease_error<T>(e: LeaseError) -> Result<Outcome<T>> {
    match e {
        LeaseError::Bus(CallError::Gone(m)) => Ok(Outcome::unavailable(
            Reason::NoAtspiBus,
            format!("{} ({m})", bus::NO_BUS_HINT),
        )),
        LeaseError::Bus(e) => Err(err(format!("IsEnabled: {}", e.message()))),
        LeaseError::Other(m) => Err(err(m)),
    }
}

fn store() -> Result<LeaseStore> {
    LeaseStore::default_store()
        .ok_or_else(|| err("no state directory (XDG_STATE_HOME or HOME) for the IsEnabled lease"))
}

// ---------------------------------------------------------------- doctor

/// `doctor.atspi`. Never activates the a11y bus. When a lease file exists and
/// none of its holders is alive any more (crash), restores IsEnabled.
pub async fn doctor() -> AtspiDoctor {
    let fut = async {
        let mut out = AtspiDoctor::default();
        let session = match bus::session().await {
            Ok(s) => s,
            Err(e) => {
                out.screen_reader = bus::screen_reader_process().is_some();
                out.error = Some(e);
                return out;
            }
        };
        let running = match bus::a11y_bus_presence(&session).await {
            Ok((running, can_activate)) => {
                out.bus = can_activate;
                running
            }
            Err(e) => {
                out.error = Some(format!("org.a11y.Bus lookup: {}", e.message()));
                false
            }
        };
        if let Some(store) = LeaseStore::default_store().filter(|s| s.exists()) {
            match lease::live_holders(&store, lease::holder_alive) {
                Some(0) if running => {
                    let st = SessionStatus { session: &session };
                    match lease::lease_release(&store, None, &st, lease::holder_alive).await {
                        Ok(r) => {
                            out.restored_stale_lease = r.restored;
                            out.lease_holders = Some(0);
                        }
                        Err(e) => out.error = Some(format!("lease sweep: {e:?}")),
                    }
                }
                n => out.lease_holders = n,
            }
        }
        if running {
            match bus::read_is_enabled(&session).await {
                Ok(v) => out.is_enabled = v,
                Err(e) => out.error = Some(format!("IsEnabled: {}", e.message())),
            }
        }
        out.screen_reader = bus::screen_reader_signals(Some(&session), running)
            .await
            .active();
        out
    };
    tokio::time::timeout(DOCTOR_DEADLINE, fut)
        .await
        .unwrap_or_else(|_| AtspiDoctor {
            error: Some("accessibility probe timed out".into()),
            ..Default::default()
        })
}

// ---------------------------------------------------------------- enable / restore

async fn session_with_bus() -> std::result::Result<(Connection, bool), Unavailable> {
    let session = bus::session()
        .await
        .map_err(|e| Unavailable::new(Reason::NoAtspiBus, format!("{} ({e})", bus::NO_BUS_HINT)))?;
    match bus::a11y_bus_presence(&session).await {
        Ok((running, true)) => Ok((session, running)),
        Ok((_, false)) => Err(Unavailable::new(Reason::NoAtspiBus, bus::NO_BUS_HINT)),
        Err(e) => Err(Unavailable::new(
            Reason::NoAtspiBus,
            format!("{} ({})", bus::NO_BUS_HINT, e.message()),
        )),
    }
}

/// Join or take the IsEnabled lease for `holder_pid` (a long-lived process,
/// e.g. the Claude main process, not the bridge itself). Turns IsEnabled on
/// unless a screen reader is active or it is already on without our lease.
/// Always pair with [`restore`] for the same holder.
pub async fn enable(holder_pid: u32) -> Result<Outcome<EnableResult>> {
    deadline(STATUS_DEADLINE, "ax-enable", async {
        let holder = lease::holder_for(holder_pid)
            .ok_or_else(|| err(format!("holder pid {holder_pid} is not running")))?;
        let store = store()?;
        let (session, _) = match session_with_bus().await {
            Ok(v) => v,
            Err(u) => return Ok(Outcome::Unavailable(u)),
        };
        let st = SessionStatus { session: &session };
        match lease::lease_enable(&store, holder, &st, lease::holder_alive).await {
            Ok(r) => {
                if r.changed {
                    tokio::time::sleep(ENABLE_SETTLE).await;
                }
                Ok(Outcome::Ok(r))
            }
            Err(e) => lease_error(e),
        }
    })
    .await
}

/// Leave the lease for `holder_pid`. IsEnabled goes back to false only when
/// no live holder is left, it is still the `true` we set, and no screen
/// reader runs.
pub async fn restore(holder_pid: u32) -> Result<Outcome<RestoreResult>> {
    deadline(STATUS_DEADLINE, "ax-restore", async {
        let store = store()?;
        let (session, running) = match session_with_bus().await {
            Ok(v) => v,
            Err(u) => return Ok(Outcome::Unavailable(u)),
        };
        if !store.exists() {
            // Nothing of ours to undo; do not activate the bus just to report.
            let is_enabled = running && bus::read_is_enabled(&session).await.unwrap_or(false);
            return Ok(Outcome::Ok(RestoreResult {
                restored: false,
                is_enabled,
                reason: Some("nothing_to_restore".into()),
                holders_left: 0,
            }));
        }
        let st = SessionStatus { session: &session };
        match lease::lease_release(&store, Some(holder_pid), &st, lease::holder_alive).await {
            Ok(r) => Ok(Outcome::Ok(r)),
            Err(e) => lease_error(e),
        }
    })
    .await
}

// ---------------------------------------------------------------- node reads

type R2<T> = std::result::Result<T, CallError>;

#[derive(Debug, Clone, Default)]
struct Ifaces {
    action: bool,
    component: bool,
    text: bool,
    editable_text: bool,
    value: bool,
    selection: bool,
}

fn parse_ifaces(names: &[String]) -> Ifaces {
    let has = |n: &str| names.iter().any(|x| x == n);
    Ifaces {
        action: has(ACTION),
        component: has(COMPONENT),
        text: has(TEXT),
        editable_text: has(EDITABLE_TEXT),
        value: has(VALUE),
        selection: has(SELECTION),
    }
}

async fn read_role(ax: &Ax, obj: &ObjRef) -> R2<Role> {
    let raw: u32 = bus::acc_call(ax, obj, ACCESSIBLE, "GetRole", &()).await?;
    Ok(role_from_u32(raw))
}

async fn read_states(ax: &Ax, obj: &ObjRef) -> R2<States> {
    let words: Vec<u32> = bus::acc_call(ax, obj, ACCESSIBLE, "GetState", &()).await?;
    Ok(States::from_words(&words))
}

async fn try_read_name(ax: &Ax, obj: &ObjRef) -> R2<String> {
    bus::acc_prop::<String>(ax, obj, ACCESSIBLE, "Name")
        .await
        .map(|s| walk::cap_label(s.trim().to_string()))
}

async fn read_name(ax: &Ax, obj: &ObjRef) -> String {
    try_read_name(ax, obj).await.unwrap_or_default()
}

/// `Accessible.AccessibleId` (at-spi2-core >= 2.34); `None` when missing.
/// Name, description and id are capped ([`walk::cap_label`]) as they are
/// read, so identity counting and `--expect-json` see what `find` prints.
async fn read_accessible_id(ax: &Ax, obj: &ObjRef) -> Option<String> {
    bus::acc_prop::<String>(ax, obj, ACCESSIBLE, "AccessibleId")
        .await
        .ok()
        .map(walk::cap_label)
}

async fn try_read_description(ax: &Ax, obj: &ObjRef) -> R2<String> {
    bus::acc_prop::<String>(ax, obj, ACCESSIBLE, "Description")
        .await
        .map(|s| walk::cap_label(s.trim().to_string()))
}

async fn read_description(ax: &Ax, obj: &ObjRef) -> String {
    try_read_description(ax, obj).await.unwrap_or_default()
}

/// `labelled-by` in AT-SPI's numbering (`AtspiRelationType`), which
/// `GetRelationSet` reports (ATK numbers its relations differently).
const LABELLED_BY: u32 = RelationType::LabelledBy as u32;

/// One entry of `Accessible.GetRelationSet` (`a(ua(so))`): type, targets.
type WireRelation = (u32, Vec<WireRef>);

/// The first [`walk::MAX_LABEL_TARGETS`] `labelled-by` targets, in the
/// relation set's order, without null refs and the node itself.
fn label_targets(relations: Vec<WireRelation>, own: &ObjRef) -> Vec<ObjRef> {
    relations
        .into_iter()
        .filter(|(kind, _)| *kind == LABELLED_BY)
        .flat_map(|(_, targets)| targets)
        .map(ObjRef::from_wire)
        .filter(|t| !t.is_null() && t != own)
        .take(walk::MAX_LABEL_TARGETS)
        .collect()
}

/// The `labelled-by` labels of one node ([`read_labels`]).
struct Labels {
    /// Every target name that could be read (capped like a name).
    names: Vec<String>,
    /// The relation set and every target's name were read.
    complete: bool,
}

/// The names of `obj`'s `labelled-by` targets, for [`NodeFacts::labels`].
/// Read only where they can change the value policy
/// ([`walk::wants_labels`] on `facts`); elsewhere nothing is sent and the
/// answer is empty and complete. Then: one `GetRelationSet`, and one `Name`
/// read per target (a target may be on another bus name), at most
/// [`walk::MAX_LABEL_TARGETS`] of them, in parallel. These reads are not
/// nodes of the walk: they use no node budget, and the walk's deadline
/// covers them (a batch it cuts off lists none of its nodes).
///
/// A failed read leaves `complete` false, keeping the names that were read
/// (a secret one still redacts). Callers treat an incomplete answer the way
/// they treat an unreadable name or description: the walk and the acted-on
/// element's own facts as no further labels (an unreadable `Name` or
/// `Description` reads as empty there too), so the field stays readable;
/// the ancestor chain of `ax-action` and `--root-ref`
/// ([`read_taint_facts`]) as a failed read, which is the strictest taint.
async fn read_labels(ax: &Ax, obj: &ObjRef, facts: &NodeFacts) -> Labels {
    if !walk::wants_labels(facts) {
        return Labels {
            names: Vec::new(),
            complete: true,
        };
    }
    let Ok(relations) =
        bus::acc_call::<_, Vec<WireRelation>>(ax, obj, ACCESSIBLE, "GetRelationSet", &()).await
    else {
        return Labels {
            names: Vec::new(),
            complete: false,
        };
    };
    let targets = label_targets(relations, obj);
    let reads = futures_util::future::join_all(targets.iter().map(|t| try_read_name(ax, t))).await;
    let complete = reads.iter().all(|r| r.is_ok());
    Labels {
        names: reads.into_iter().filter_map(|r| r.ok()).collect(),
        complete,
    }
}

/// Everything the redaction rules look at, or `None` when any read fails
/// (the `labelled-by` labels included, see [`read_labels`]).
async fn read_taint_facts(ax: &Ax, obj: &ObjRef) -> Option<NodeFacts> {
    let (role, states, name, description, ifaces) = tokio::join!(
        read_role(ax, obj),
        read_states(ax, obj),
        try_read_name(ax, obj),
        try_read_description(ax, obj),
        bus::acc_call::<_, Vec<String>>(ax, obj, ACCESSIBLE, "GetInterfaces", &()),
    );
    let ifaces = parse_ifaces(&ifaces.ok()?);
    let mut facts = NodeFacts {
        role: Some(role.ok()?),
        name: name.ok()?,
        description: description.ok()?,
        states: states.ok()?,
        n_actions: 0,
        editable_text_iface: ifaces.editable_text,
        text_iface: ifaces.text,
        value_iface: ifaces.value,
        labels: Vec::new(),
    };
    let labels = read_labels(ax, obj, &facts).await;
    if !labels.complete {
        return None;
    }
    facts.labels = labels.names;
    Some(facts)
}

async fn read_ifaces(ax: &Ax, obj: &ObjRef) -> Ifaces {
    bus::acc_call::<_, Vec<String>>(ax, obj, ACCESSIBLE, "GetInterfaces", &())
        .await
        .map(|v| parse_ifaces(&v))
        .unwrap_or_default()
}

async fn read_extents(ax: &Ax, obj: &ObjRef) -> Option<Rect> {
    // CoordType 0 = SCREEN.
    let (x, y, width, height): (i32, i32, i32, i32) =
        bus::acc_call(ax, obj, COMPONENT, "GetExtents", &(0u32,))
            .await
            .ok()?;
    Some(Rect::new(x, y, width, height)).filter(Rect::usable)
}

async fn read_n_actions(ax: &Ax, obj: &ObjRef) -> i32 {
    bus::acc_prop::<i32>(ax, obj, ACTION, "NActions")
        .await
        .unwrap_or(0)
        .max(0)
}

async fn read_action_names(ax: &Ax, obj: &ObjRef, n: i32) -> Vec<String> {
    let names = (0..n.min(MAX_ACTION_NAMES)).map(|i| async move {
        bus::acc_call::<_, String>(ax, obj, ACTION, "GetName", &(i,))
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    });
    futures_util::future::join_all(names).await
}

/// Children of `obj`, at most `limit`. Returns (children, dropped_any).
async fn read_children(
    ax: &Ax,
    obj: &ObjRef,
    child_count: i32,
    limit: usize,
) -> (Vec<ObjRef>, bool) {
    let count = usize::try_from(child_count).unwrap_or(0);
    if count == 0 || limit == 0 {
        return (Vec::new(), count > 0);
    }
    if count <= limit
        && let Ok(list) =
            bus::acc_call::<_, Vec<WireRef>>(ax, obj, ACCESSIBLE, "GetChildren", &()).await
    {
        let dropped = list.len() > limit;
        let refs = list
            .into_iter()
            .take(limit)
            .map(ObjRef::from_wire)
            .filter(|r| !r.is_null())
            .collect();
        return (refs, dropped);
    }
    // Large container (or GetChildren failed): indexed reads, bounded.
    let take = count.min(limit);
    let refs: Vec<ObjRef> = stream::iter(0..take)
        .map(|i| async move {
            let i = i32::try_from(i).unwrap_or(i32::MAX);
            bus::acc_call::<_, WireRef>(ax, obj, ACCESSIBLE, "GetChildAtIndex", &(i,))
                .await
                .ok()
                .map(ObjRef::from_wire)
        })
        .buffered(CONCURRENCY)
        .filter_map(|r| async move { r.filter(|r| !r.is_null()) })
        .collect()
        .await;
    (refs, count > limit)
}

struct NodeRead {
    facts: NodeFacts,
    ifaces: Ifaces,
    child_count: i32,
    /// `ChildCount` could be read (else `child_count` is 0).
    child_count_read: bool,
    description_read: bool,
    accessible_id: Option<String>,
}

/// One node of the walk. `labels_matter`: the node is not under a taint
/// already (one decides its value and its children's on its own), so its
/// `labelled-by` labels may be read ([`read_labels`]).
async fn read_node(
    ax: &Ax,
    obj: &ObjRef,
    want_description: bool,
    labels_matter: bool,
) -> R2<NodeRead> {
    let (role, states, name, ifaces, child_count, accessible_id) = tokio::join!(
        read_role(ax, obj),
        read_states(ax, obj),
        read_name(ax, obj),
        read_ifaces(ax, obj),
        bus::acc_prop::<i32>(ax, obj, ACCESSIBLE, "ChildCount"),
        read_accessible_id(ax, obj),
    );
    let states = states?;
    let role = role.unwrap_or(Role::Unknown);
    let mut facts = NodeFacts {
        role: Some(role),
        name,
        description: String::new(),
        states,
        n_actions: 0,
        editable_text_iface: ifaces.editable_text,
        text_iface: ifaces.text,
        value_iface: ifaces.value,
        labels: Vec::new(),
    };
    // The description can make an editable or text-like node a secret
    // (redaction), so it is read for those even without a title filter.
    let want_description = want_description || walk::label_can_redact(&facts);
    // The labels are read next to the description, decided on the name
    // alone: a secret description would make them moot, but is rare.
    let (n_actions, description, labels) = tokio::join!(
        async {
            if ifaces.action {
                read_n_actions(ax, obj).await
            } else {
                0
            }
        },
        async {
            if want_description {
                read_description(ax, obj).await
            } else {
                String::new()
            }
        },
        async {
            if labels_matter {
                read_labels(ax, obj, &facts).await.names
            } else {
                Vec::new()
            }
        }
    );
    facts.n_actions = n_actions;
    facts.description = description;
    facts.labels = labels;
    Ok(NodeRead {
        facts,
        ifaces,
        child_count_read: child_count.is_ok(),
        child_count: child_count.unwrap_or(0).max(0),
        description_read: want_description,
        accessible_id,
    })
}

/// Value preview under the (inherited) redaction policy: (value, redacted).
async fn read_value(
    ax: &Ax,
    obj: &ObjRef,
    facts: &NodeFacts,
    taint: Taint,
) -> (Option<String>, bool) {
    match value_policy_in(facts, taint) {
        ValuePolicy::Skip => (None, false),
        ValuePolicy::Redacted => (None, true),
        ValuePolicy::Read => {
            if walk::reads_text(facts) {
                let count: i32 = bus::acc_prop(ax, obj, TEXT, "CharacterCount")
                    .await
                    .unwrap_or(0);
                if count > 0 {
                    let end = count.min(walk::VALUE_PREVIEW_CHARS as i32 + 1);
                    if let Ok(text) =
                        bus::acc_call::<_, String>(ax, obj, TEXT, "GetText", &(0i32, end)).await
                    {
                        let mut v = walk::preview(&text);
                        if let Some(v) = v.as_mut()
                            && count > end
                            && !v.ends_with("...")
                        {
                            v.push_str("...");
                        }
                        if v.is_some() {
                            return (v, false);
                        }
                    }
                }
            }
            if facts.value_iface
                && let Ok(v) = bus::acc_prop::<f64>(ax, obj, VALUE, "CurrentValue").await
            {
                return (Some(walk::format_number(v)), false);
            }
            (None, false)
        }
    }
}

// ---------------------------------------------------------------- app + window lookup

struct AppRoot {
    obj: ObjRef,
    name: String,
    pid: Option<u32>,
}

struct Located {
    app: AppRoot,
    matched_by: MatchedBy,
    window: ObjRef,
    title: String,
    extents: Option<Rect>,
    /// `Some` when the request had `--window-ref`: whether it was used.
    window_ref_used: Option<bool>,
}

async fn list_roots(ax: &Ax) -> Result<Outcome<Vec<ObjRef>>> {
    let registry = ObjRef {
        bus: REGISTRY.into(),
        path: ROOT_PATH.into(),
    };
    match bus::acc_call::<_, Vec<WireRef>>(ax, &registry, ACCESSIBLE, "GetChildren", &()).await {
        Ok(r) => Ok(Outcome::Ok(
            r.into_iter()
                .map(ObjRef::from_wire)
                .filter(|r| !r.is_null())
                .take(MAX_APPS)
                .collect(),
        )),
        // The bus runs but the registry daemon (at-spi2-registryd) does not.
        Err(CallError::Gone(m)) => Ok(Outcome::unavailable(
            Reason::NoAtspiBus,
            format!("{} (AT-SPI registry: {m})", bus::NO_BUS_HINT),
        )),
        Err(e) => Err(err(format!("AT-SPI registry: {}", e.message()))),
    }
}

/// Apps whose pid equals the hint's pid, when any.
fn split_by_pid(apps: Vec<AppRoot>, pid: Option<u32>) -> (Vec<AppRoot>, Vec<AppRoot>) {
    match pid {
        Some(pid) => apps.into_iter().partition(|a| a.pid == Some(pid)),
        None => (Vec::new(), apps),
    }
}

/// Name match against the hint's app id, then WM_CLASS. Never "every app".
fn match_by_name(apps: Vec<AppRoot>, hint: &WindowHint) -> (Vec<AppRoot>, MatchedBy) {
    let by_app_id = app_needles(&WindowHint {
        app_id: hint.app_id.clone(),
        ..Default::default()
    });
    let all = app_needles(hint);
    if all.is_empty() {
        return (Vec::new(), MatchedBy::Name);
    }
    let matched: Vec<AppRoot> = apps
        .into_iter()
        .filter(|a| app_name_matches(&a.name, &all))
        .collect();
    let via_app_id = !by_app_id.is_empty()
        && matched
            .iter()
            .all(|a| app_name_matches(&a.name, &by_app_id));
    let how = if via_app_id {
        MatchedBy::AppId
    } else {
        MatchedBy::Name
    };
    (matched, how)
}

/// Pids first (cheap, decisive); names only for the apps still in question.
async fn select_apps(ax: &Ax, roots: Vec<ObjRef>, hint: &WindowHint) -> (Vec<AppRoot>, MatchedBy) {
    let with_pid: Vec<AppRoot> = stream::iter(roots)
        .map(|obj| async move {
            let pid = bus::peer_pid(ax, &obj.bus).await;
            AppRoot {
                obj,
                name: String::new(),
                pid,
            }
        })
        .buffered(CONCURRENCY)
        .collect()
        .await;
    let (by_pid, rest) = split_by_pid(with_pid, hint.pid);
    let need_names = if by_pid.is_empty() { rest } else { by_pid };
    let named: Vec<AppRoot> = stream::iter(need_names)
        .map(|mut app| async move {
            app.name = read_name(ax, &app.obj).await;
            app
        })
        .buffered(CONCURRENCY)
        .collect()
        .await;
    if hint.pid.is_some() && named.iter().any(|a| a.pid == hint.pid) {
        return (named, MatchedBy::Pid);
    }
    match_by_name(named, hint)
}

struct WindowRow {
    app_idx: usize,
    obj: ObjRef,
    cand: WindowCandidate,
}

async fn app_windows(
    ax: &Ax,
    app_idx: usize,
    app: &AppRoot,
    want_extents: bool,
) -> (Vec<WindowRow>, usize) {
    let count: i32 = bus::acc_prop(ax, &app.obj, ACCESSIBLE, "ChildCount")
        .await
        .unwrap_or(0);
    let (children, _) = read_children(ax, &app.obj, count, MAX_APP_CHILDREN).await;
    let n_children = children.len();
    let rows: Vec<(WindowRow, Role)> = stream::iter(children)
        .map(|obj| async move {
            let (role, states, title, extents) = tokio::join!(
                read_role(ax, &obj),
                read_states(ax, &obj),
                read_name(ax, &obj),
                async {
                    if want_extents {
                        read_extents(ax, &obj).await
                    } else {
                        None
                    }
                }
            );
            let states = states.unwrap_or_default();
            (
                WindowRow {
                    app_idx,
                    obj,
                    cand: WindowCandidate {
                        title,
                        showing: states.has(state::SHOWING),
                        extents,
                    },
                },
                role.unwrap_or(Role::Unknown),
            )
        })
        .buffered(CONCURRENCY)
        .collect()
        .await;
    let windows: Vec<WindowRow> = if rows.iter().any(|(_, role)| is_window_role(*role)) {
        rows.into_iter()
            .filter(|(_, role)| is_window_role(*role))
            .map(|(row, _)| row)
            .collect()
    } else {
        // Toolkits that use another role for toplevels: every child is a candidate.
        rows.into_iter().map(|(row, _)| row).collect()
    };
    (windows, n_children)
}

async fn not_found_hint(a11y: &A11y) -> String {
    let mut hint = String::from(
        "No accessible application matched this window. Chromium/Electron apps register \
         only when started with --force-renderer-accessibility.",
    );
    if let Ok(false) = bus::read_is_enabled(&a11y.session).await {
        hint.push_str(
            " Desktop accessibility is off (IsEnabled=false): Qt and Chromium apps \
             register only after ax-enable.",
        );
    } else {
        hint.push_str(" Apps started before accessibility was enabled may need a restart.");
    }
    hint
}

/// `--window-ref` is used only when it is a showing, non-defunct direct
/// child of the matched app's root on that app's bus.
fn accept_window_ref(parent: &R2<ObjRef>, app_root: &ObjRef, states: &R2<States>) -> bool {
    let child_of_root = matches!(parent, Ok(p) if p == app_root);
    let live_and_showing = matches!(
        states,
        Ok(s) if !s.has(state::DEFUNCT) && s.has(state::SHOWING)
    );
    child_of_root && live_and_showing
}

/// The window `--window-ref` names, when it passes [`accept_window_ref`]
/// for one of the matched apps.
async fn window_from_ref(ax: &Ax, apps: &[AppRoot], window_ref: &str) -> Option<(usize, ObjRef)> {
    let obj = ObjRef::parse(window_ref).filter(|r| !r.is_null())?;
    let app_idx = apps.iter().position(|a| a.obj.bus == obj.bus)?;
    let (parent, states) = tokio::join!(bus::acc_parent(ax, &obj), read_states(ax, &obj));
    accept_window_ref(&parent, &apps[app_idx].obj, &states).then_some((app_idx, obj))
}

async fn locate(
    a11y: &A11y,
    hint: &WindowHint,
    window_ref: Option<&str>,
) -> Result<Outcome<Located>> {
    let ax = &a11y.conn;
    let roots = match list_roots(ax).await? {
        Outcome::Ok(r) => r,
        Outcome::Unavailable(u) => return Ok(Outcome::Unavailable(u)),
    };
    let (apps, matched_by) = select_apps(ax, roots, hint).await;
    if apps.is_empty() {
        return Ok(Outcome::unavailable(
            Reason::AppNotFound,
            not_found_hint(a11y).await,
        ));
    }
    if let Some(window_ref) = window_ref
        && let Some((app_idx, window)) = window_from_ref(ax, &apps, window_ref).await
    {
        let (title, extents) = tokio::join!(read_name(ax, &window), read_extents(ax, &window));
        let app = apps
            .into_iter()
            .nth(app_idx)
            .ok_or_else(|| err("app index"))?;
        return Ok(Outcome::Ok(Located {
            app,
            matched_by,
            window,
            title,
            extents,
            window_ref_used: Some(true),
        }));
    }
    let window_ref_used = window_ref.map(|_| false);
    let want_extents = hint.rect_screen_logical.is_some() || hint.x11;
    let per_app: Vec<(Vec<WindowRow>, usize)> = stream::iter(apps.iter().enumerate())
        .map(|(i, app)| app_windows(ax, i, app, want_extents))
        .buffered(CONCURRENCY)
        .collect()
        .await;
    let total_children: usize = per_app.iter().map(|(_, n)| *n).sum();
    let rows: Vec<WindowRow> = per_app.into_iter().flat_map(|(rows, _)| rows).collect();
    if rows.is_empty() {
        if total_children == 0 {
            return Ok(Outcome::unavailable(Reason::NoTreeExposed, SKELETON_HINT));
        }
        return Ok(Outcome::unavailable(
            Reason::AppNotFound,
            not_found_hint(a11y).await,
        ));
    }
    let cands: Vec<WindowCandidate> = rows.iter().map(|r| r.cand.clone()).collect();
    // On X11 the bridge rect is global like AT-SPI SCREEN coords, so it can break ties.
    let tie_rect = if hint.x11 {
        hint.rect_screen_logical
    } else {
        None
    };
    match choose_window(
        &cands,
        hint.title.as_deref(),
        tie_rect,
        matched_by == MatchedBy::Pid,
    ) {
        WindowChoice::One(i) => {
            let row = rows.into_iter().nth(i).ok_or_else(|| err("window index"))?;
            let app = apps
                .into_iter()
                .nth(row.app_idx)
                .ok_or_else(|| err("app index"))?;
            let extents = match row.cand.extents {
                Some(e) => Some(e),
                None => read_extents(ax, &row.obj).await,
            };
            Ok(Outcome::Ok(Located {
                app,
                matched_by,
                window: row.obj,
                title: row.cand.title,
                extents,
                window_ref_used,
            }))
        }
        WindowChoice::Ambiguous(titles) => Ok(Outcome::Unavailable(
            Unavailable::new(
                Reason::AmbiguousWindow,
                "Several windows of this app match; pass a window whose title is unique.",
            )
            .with_candidates(titles),
        )),
        WindowChoice::None => Ok(Outcome::unavailable(
            Reason::AppNotFound,
            "The app is accessible, but none of its windows matches this window's title.",
        )),
    }
}

async fn toolkit_name(ax: &Ax, app: &ObjRef) -> Option<String> {
    bus::acc_prop::<String>(ax, app, APPLICATION, "ToolkitName")
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------- find

struct Hit {
    index: u32,
    obj: ObjRef,
    read: NodeRead,
    taint: Taint,
    clip: Option<Rect>,
    depth: u32,
    path: Vec<u32>,
    /// Walk indices of the ancestors, root first.
    ancestors: Vec<u32>,
}

struct WalkOutput {
    hits: Vec<Hit>,
    below_root: Vec<Role>,
    budget: Budget,
    identities: IdentityCounts,
}

struct QItem {
    obj: ObjRef,
    depth: u32,
    taint: Taint,
    /// Visible area from the nearest scrolling ancestors (SCREEN extents).
    clip: Option<Rect>,
    /// Child positions from the walk root.
    path: Vec<u32>,
    /// Walk indices of the ancestors, root first.
    ancestors: Vec<u32>,
}

/// A node whose children the walk reads next.
struct Expand {
    obj: ObjRef,
    index: u32,
    depth: u32,
    child_count: i32,
    taint: Taint,
    clip: Option<Rect>,
    clips: bool,
    path: Vec<u32>,
    ancestors: Vec<u32>,
}

/// BFS below `root`. `root_taint` is inherited from the root's ancestors
/// (`Taint::None` for the window frame).
async fn walk_window(
    ax: &Ax,
    root: &ObjRef,
    root_taint: Taint,
    req: &FindRequest,
    deadline: Instant,
) -> WalkOutput {
    let (max_nodes, max_depth) = clamp_limits(req.max_nodes, req.max_depth);
    let mut budget = Budget::new(max_nodes, max_depth);
    let want_description = req
        .title_contains
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let mut queue: VecDeque<QItem> = VecDeque::from([QItem {
        obj: root.clone(),
        depth: 0,
        taint: root_taint,
        clip: None,
        path: Vec::new(),
        ancestors: Vec::new(),
    }]);
    let mut next_index: u32 = 0;
    let mut hits = Vec::new();
    let mut below_root = Vec::new();
    let mut identities = IdentityCounts::default();

    while !queue.is_empty() {
        if Instant::now() >= deadline {
            budget.deadline();
            break;
        }
        let mut batch = Vec::new();
        while batch.len() < CONCURRENCY {
            let Some(item) = queue.pop_front() else { break };
            if !budget.admit_node() {
                queue.clear();
                break;
            }
            batch.push((item, next_index));
            next_index += 1;
        }
        if batch.is_empty() {
            break;
        }
        let reads = futures_util::future::join_all(batch.iter().map(|(item, _)| {
            read_node(ax, &item.obj, want_description, item.taint == Taint::None)
        }));
        let Ok(reads) = tokio::time::timeout_at(deadline, reads).await else {
            budget.deadline();
            break;
        };
        let mut expand: Vec<Expand> = Vec::new();
        for ((item, index), read) in batch.into_iter().zip(reads) {
            let is_root = item.depth == 0;
            let Ok(read) = read else {
                if !is_root {
                    identities.missed();
                }
                continue;
            };
            let showing = read.facts.states.has(state::SHOWING);
            if !is_root {
                below_root.push(read.facts.role());
            }
            let visible = req.include_hidden || showing;
            if !is_root && visible {
                identities.add(IdentityKey::of(
                    role_name(read.facts.role()),
                    &read.facts.name,
                    read.accessible_id.as_deref(),
                    item.taint,
                ));
            }
            if (is_root || visible) && !read.child_count_read {
                // Its children cannot be walked: a twin may be among them.
                identities.missed();
            }
            let taint_below = child_taint(item.taint, &read.facts);
            if (is_root || visible) && budget.admit_children(item.depth, read.child_count) {
                let clips = walk::is_clip_role(read.facts.role()) && read.ifaces.component;
                let mut ancestors = item.ancestors.clone();
                ancestors.push(index);
                expand.push(Expand {
                    obj: item.obj.clone(),
                    index,
                    depth: item.depth,
                    child_count: read.child_count,
                    taint: taint_below,
                    clip: item.clip,
                    clips,
                    path: item.path.clone(),
                    ancestors,
                });
            }
            if !is_root
                && visible
                && walk::listed(
                    &read.facts,
                    read.child_count,
                    req.skeleton,
                    req.role.as_deref(),
                    req.title_contains.as_deref(),
                    req.all,
                    item.taint,
                )
            {
                hits.push(Hit {
                    index,
                    obj: item.obj,
                    read,
                    taint: item.taint,
                    clip: item.clip,
                    depth: item.depth,
                    path: item.path,
                    ancestors: item.ancestors,
                });
            }
        }
        let limit = budget.remaining().saturating_sub(queue.len());
        let child_reads = futures_util::future::join_all(expand.iter().map(|e| async move {
            let own = if e.clips {
                read_extents(ax, &e.obj).await
            } else {
                None
            };
            (
                read_children(ax, &e.obj, e.child_count, limit).await,
                walk::child_clip(e.clip, own),
            )
        }));
        let Ok(child_reads) = tokio::time::timeout_at(deadline, child_reads).await else {
            budget.deadline();
            break;
        };
        for (e, ((mut children, dropped), clip)) in expand.into_iter().zip(child_reads) {
            if dropped {
                budget.dropped_children();
            }
            // A child on another bus (an embedded socket/plug) is outside the
            // scope's bus, so nothing could act on it: not walked.
            children.retain(|c| c.bus == root.bus);
            if !walk::child_list_complete(Some(e.child_count), limit, children.len()) {
                identities.missed();
            }
            debug_assert!(e.ancestors.last() == Some(&e.index));
            for (position, child) in children.into_iter().enumerate() {
                let mut path = e.path.clone();
                path.push(u32::try_from(position).unwrap_or(u32::MAX));
                queue.push_back(QItem {
                    obj: child,
                    depth: e.depth + 1,
                    taint: e.taint,
                    clip,
                    path,
                    ancestors: e.ancestors.clone(),
                });
            }
        }
    }
    WalkOutput {
        hits,
        below_root,
        budget,
        identities,
    }
}

fn element_base(hit: &Hit) -> Element {
    let role = hit.read.facts.role();
    Element {
        index: hit.index,
        element_ref: hit.obj.id(),
        role: role_name(role).to_string(),
        ax_role: ax_role(role).to_string(),
        name: name_in(&hit.read.facts.name, hit.taint),
        description: String::new(),
        states: hit.read.facts.states.labels(),
        actions: Vec::new(),
        value: None,
        value_redacted: value_policy_in(&hit.read.facts, hit.taint) == ValuePolicy::Redacted,
        rect_window: None,
        rect_screen: None,
        accessible_id: accessible_id_in(hit.read.accessible_id.as_deref(), hit.taint),
        depth: hit.depth,
        parent_index: None,
        path: hit.path.clone(),
        unique: None,
        child_count: None,
    }
}

/// Fill `parent_index` and `unique` once the listed set is final.
fn link_identity(
    elements: &mut [Element],
    ancestors: &HashMap<u32, Vec<u32>>,
    identities: &IdentityCounts,
    whole_window: bool,
) {
    let listed: HashSet<u32> = elements.iter().map(|e| e.index).collect();
    for el in elements.iter_mut() {
        el.parent_index = ancestors
            .get(&el.index)
            .and_then(|a| nearest_listed(a, &listed));
        let key = IdentityKey {
            role: el.role.clone(),
            name: el.name.clone(),
            accessible_id: el.accessible_id.clone(),
        };
        el.unique = identities.unique(&key, whole_window);
    }
}

async fn element_details(ax: &Ax, hit: Hit, frame: Option<Rect>, mapping: FrameMapping) -> Element {
    let mut el = element_base(&hit);
    let Hit {
        obj, read, taint, ..
    } = hit;
    let description = async {
        if read.description_read {
            read.facts.description.clone()
        } else {
            read_description(ax, &obj).await
        }
    };
    let actions = async {
        if read.facts.n_actions > 0 {
            read_action_names(ax, &obj, read.facts.n_actions).await
        } else {
            Vec::new()
        }
    };
    let extents = async {
        if read.ifaces.component {
            read_extents(ax, &obj).await
        } else {
            None
        }
    };
    let (description, actions, extents, (value, value_redacted)) = tokio::join!(
        description,
        actions,
        extents,
        read_value(ax, &obj, &read.facts, taint)
    );
    el.description = name_in(&description, taint);
    el.actions = actions.into_iter().filter(|a| !a.is_empty()).collect();
    el.value = value;
    el.value_redacted = value_redacted;
    el.rect_window = match (extents, frame) {
        (Some(e), Some(f)) => Some(e.translated(-f.x, -f.y)),
        _ => None,
    };
    el.rect_screen = extents.and_then(|e| mapping.to_screen(e));
    el
}

/// Find elements in the window the hint describes.
pub async fn find(req: &FindRequest) -> Result<Outcome<FindResult>> {
    let start = Instant::now();
    let limits = walk::find_limits(req.deadline_ms);
    deadline(limits.command, "ax-find", find_inner(req, start, limits)).await
}

fn stale_root() -> Unavailable {
    Unavailable::new(
        Reason::StaleElement,
        "The --root-ref element no longer exists. Call app_ax_find again to get fresh elements.",
    )
}

fn root_out_of_scope() -> Unavailable {
    Unavailable::new(
        Reason::OutOfScope,
        "The --root-ref element is not inside the window this scope names. Call app_ax_find again.",
    )
}

/// `--root-ref --scope`: the same checks `ax-action` applies before acting.
/// Returns the root and the taint it inherits from its ancestors.
async fn check_root(
    ax: &Ax,
    located: &Located,
    root_ref: &str,
    root_scope: &str,
) -> Result<std::result::Result<(ObjRef, Taint), Unavailable>> {
    let scope =
        Scope::parse(root_scope).ok_or_else(|| err(format!("invalid scope {root_scope:?}")))?;
    let root = ObjRef::parse(root_ref)
        .filter(|r| !r.is_null())
        .ok_or_else(|| err(format!("invalid root ref {root_ref:?}")))?;
    if !names_window(&scope, &located.window, located.app.pid) || !same_bus(&scope, &root) {
        return Ok(Err(root_out_of_scope()));
    }
    if bus::peer_pid(ax, &scope.bus).await != scope.pid {
        return Ok(Err(stale_root()));
    }
    match read_states(ax, &root).await {
        Ok(s) if s.has(state::DEFUNCT) => return Ok(Err(stale_root())),
        Ok(_) => {}
        Err(CallError::Gone(_)) => return Ok(Err(stale_root())),
        Err(e) => return Err(err(format!("read root state: {}", e.message()))),
    }
    match reaches_window(
        &scope,
        &root,
        |o| async move { bus::acc_parent(ax, &o).await },
    )
    .await
    {
        ScopeCheck::Inside => {}
        ScopeCheck::Outside => return Ok(Err(root_out_of_scope())),
        ScopeCheck::Gone => return Ok(Err(stale_root())),
    }
    let taint = ancestor_taint(ax, &root, &scope.window_path).await;
    Ok(Ok((root, taint)))
}

async fn find_inner(
    req: &FindRequest,
    start: Instant,
    limits: walk::FindLimits,
) -> Result<Outcome<FindResult>> {
    let end = start + limits.command;
    let a11y = match bus::connect_a11y().await {
        Outcome::Ok(a) => a,
        Outcome::Unavailable(u) => return Ok(Outcome::Unavailable(u)),
    };
    let ax = &a11y.conn;
    let located = match locate(&a11y, &req.window, req.window_ref.as_deref()).await? {
        Outcome::Ok(l) => l,
        Outcome::Unavailable(u) => return Ok(Outcome::Unavailable(u)),
    };
    // `--window-ref` may name another window than the one the hint's rects
    // describe: then nothing is mapped to screen from them.
    let ref_geometry_ok = located.window_ref_used != Some(true)
        || crate::frame::window_ref_geometry_ok(
            req.window.title.as_deref(),
            &located.title,
            req.window.x11,
            located.extents,
            req.window.rect_screen_logical,
            req.window.client_rect_screen_logical,
        );
    let mapping = match located.extents {
        _ if !ref_geometry_ok => FrameMapping::UNKNOWN,
        Some(frame) => classify_frame(
            frame,
            req.window.rect_screen_logical,
            req.window.client_rect_screen_logical,
            req.window.x11,
        ),
        None if req.window.x11 => classify_frame(
            Rect::default(),
            req.window.rect_screen_logical,
            req.window.client_rect_screen_logical,
            true,
        ),
        None => FrameMapping::UNKNOWN,
    };
    let rooted = match (req.root_ref.as_deref(), req.root_scope.as_deref()) {
        (Some(root_ref), Some(root_scope)) => {
            match check_root(ax, &located, root_ref, root_scope).await? {
                Ok(root) => Some(root),
                Err(u) => return Ok(Outcome::Unavailable(u)),
            }
        }
        (None, None) => None,
        _ => return Err(err("--root-ref and --scope need each other")),
    };
    // Leave room for the detail reads inside the operation deadline.
    let walk_end = match limits.walk_from_start {
        Some(walk) => start + walk,
        None => (Instant::now() + walk::WALK_DEADLINE).min(end - walk::DETAIL_GRACE),
    };
    let (walk_root, root_taint) = match &rooted {
        Some((root, taint)) => (root, *taint),
        None => (&located.window, Taint::None),
    };
    let (walked, toolkit) = tokio::join!(
        walk_window(ax, walk_root, root_taint, req, walk_end),
        toolkit_name(ax, &located.app.obj)
    );
    // A rooted walk never answers no_tree_exposed: an empty list is an answer.
    if rooted.is_none() && !walked.budget.truncated() && walk::is_skeleton(&walked.below_root) {
        return Ok(Outcome::unavailable(Reason::NoTreeExposed, SKELETON_HINT));
    }
    let detail_end = end - Duration::from_millis(200);
    let frame = located.extents;
    let include_hidden = req.include_hidden;
    let ancestors: HashMap<u32, Vec<u32>> = walked
        .hits
        .iter()
        .map(|h| (h.index, h.ancestors.clone()))
        .collect();
    let skeleton = req.skeleton;
    let mut elements: Vec<Element> = stream::iter(walked.hits)
        .map(|hit| async move {
            let mut fallback = element_base(&hit);
            let clip = hit.clip;
            let child_count = skeleton.then(|| u32::try_from(hit.read.child_count).unwrap_or(0));
            fallback.child_count = child_count;
            let mut el =
                tokio::time::timeout_at(detail_end, element_details(ax, hit, frame, mapping))
                    .await
                    .unwrap_or(fallback);
            el.child_count = child_count;
            // Scrolled-out rows still report `showing`: clip them to the
            // nearest scrolling ancestor, else to the window frame.
            let extents = match (el.rect_window, frame) {
                (Some(r), Some(f)) => Some(r.translated(f.x, f.y)),
                _ => None,
            };
            walk::keep_visible(extents, clip, frame, include_hidden).then_some(el)
        })
        .buffer_unordered(CONCURRENCY)
        .filter_map(|e| async move { e })
        .collect()
        .await;
    elements.sort_by_key(|e| e.index);
    link_identity(
        &mut elements,
        &ancestors,
        &walked.identities,
        !walked.budget.truncated() && rooted.is_none(),
    );

    let scope = Scope {
        bus: located.window.bus.clone(),
        window_path: located.window.path.clone(),
        pid: located.app.pid,
    };
    Ok(Outcome::Ok(FindResult {
        app: AppInfo {
            name: located.app.name,
            pid: located.app.pid,
            toolkit,
        },
        matched_by: located.matched_by,
        scope: scope.encode(),
        window: WindowInfo {
            id: req.window.id.clone(),
            title: located.title,
            element_ref: located.window.id(),
            rect_screen: req.window.rect_screen_logical.filter(|_| ref_geometry_ok),
            output: req.window.output.clone(),
            frame_class: mapping.class,
        },
        coords: if mapping.is_screen() {
            Coords::Screen
        } else {
            Coords::WindowOnly
        },
        elements,
        truncated: walked.budget.truncated(),
        truncated_reason: walked.budget.reason,
        total_seen: walked.budget.seen,
        window_ref_used: located.window_ref_used,
        root_ref: rooted.map(|(root, _)| root.id()),
    }))
}

// ---------------------------------------------------------------- action

fn stale(hint: &str) -> Outcome<ActionResult> {
    Outcome::unavailable(
        Reason::StaleElement,
        format!("{hint} Call app_ax_find again to get fresh elements."),
    )
}

/// The element vanished while or after a call that can change the app was
/// made: its effect is unknown.
fn stale_sent(hint: &str) -> Outcome<ActionResult> {
    Outcome::Unavailable(
        Unavailable::new(
            Reason::StaleElement,
            format!(
                "{hint} The action may or may not have happened; check before repeating it. \
                 Call app_ax_find again to get fresh elements."
            ),
        )
        .with_delivery(Delivery::SentUnverified),
    )
}

fn element_changed() -> Outcome<ActionResult> {
    Outcome::unavailable(
        Reason::ElementChanged,
        "The element at this ref is no longer the one that was listed; list the window again.",
    )
}

/// Every `ax-action` answer carries `delivery`; an unavailable answer that
/// did not set one sent nothing.
fn with_delivery(out: Outcome<ActionResult>) -> Outcome<ActionResult> {
    match out {
        Outcome::Unavailable(u) if u.delivery.is_none() => {
            Outcome::Unavailable(u.with_delivery(Delivery::NotSent))
        }
        other => other,
    }
}

fn out_of_scope() -> Outcome<ActionResult> {
    Outcome::unavailable(
        Reason::OutOfScope,
        "The element is not inside the window app_ax_find searched. Call app_ax_find again.",
    )
}

/// Taint inherited from the ancestors up to the window, by the walk's own
/// rule ([`walk::inherited_taint`]): password text, terminals and
/// secret-labelled editable ancestors (name, description or `labelled-by`
/// labels), outermost first. A Parent or facts read that fails before the
/// window is reached is the strictest taint.
async fn ancestor_taint(ax: &Ax, obj: &ObjRef, window_path: &str) -> Taint {
    // Nearest ancestor first.
    let mut chain: Vec<Option<NodeFacts>> = Vec::new();
    let mut reached = false;
    let mut cur = obj.clone();
    for _ in 0..=crate::scope::MAX_PARENT_STEPS {
        if cur.path == window_path {
            reached = true;
            break;
        }
        let Ok(parent) = bus::acc_parent(ax, &cur).await else {
            break;
        };
        if parent.is_null() || parent.bus != obj.bus {
            break;
        }
        let facts = read_taint_facts(ax, &parent).await;
        let failed = facts.is_none();
        chain.push(facts);
        if failed {
            break;
        }
        cur = parent;
    }
    chain.reverse();
    walk::inherited_taint(&chain, reached)
}

/// The element's state after an action. `taint` already carries its own
/// redaction (role, name, description and `labelled-by` labels, read before
/// acting) besides the inherited one, so those are not read again here.
async fn post_state(ax: &Ax, obj: &ObjRef, taint: Taint) -> Option<PostState> {
    let (role, states, name, ifaces) = tokio::join!(
        read_role(ax, obj),
        read_states(ax, obj),
        read_name(ax, obj),
        read_ifaces(ax, obj)
    );
    let states = states.ok()?;
    let role = role.unwrap_or(Role::Unknown);
    let facts = NodeFacts {
        role: Some(role),
        name,
        description: String::new(),
        states,
        n_actions: 0,
        editable_text_iface: ifaces.editable_text,
        text_iface: ifaces.text,
        value_iface: ifaces.value,
        labels: Vec::new(),
    };
    let (value, value_redacted) = read_value(ax, obj, &facts, taint).await;
    Some(PostState {
        focused: states.has(state::FOCUSED),
        checked: checkable(role, &states).then(|| states.has(state::CHECKED)),
        value,
        value_redacted,
        expanded: expandable(&states).then(|| states.has(state::EXPANDED)),
        selected: selectable(&states).then(|| states.has(state::SELECTED)),
    })
}

/// Read-back window after a sent `ensure-*` / `set-value` (toolkits such as
/// GTK 3 run the action from an idle handler, after the reply).
const READBACK_WINDOW: Duration = Duration::from_millis(1500);
const READBACK_INTERVAL: Duration = Duration::from_millis(100);

/// Poll `check` until it reports the goal (`Some(true)`) or the window ends.
/// `None` = the last read failed.
async fn read_back<F, Fut>(check: F) -> Option<bool>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Option<bool>>,
{
    let end = Instant::now() + READBACK_WINDOW;
    loop {
        let seen = check().await;
        if seen == Some(true) || Instant::now() >= end {
            return seen;
        }
        tokio::time::sleep(READBACK_INTERVAL).await;
    }
}

/// How a call that can change the app went.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Replied(bool),
    /// No (usable) reply in time (a modal dialog blocks it): dispatched,
    /// effect unknown.
    NoReply,
    /// The element vanished: stale, effect unknown.
    Gone,
    /// The app answered with a D-Bus error reply (unsupported method,
    /// refused write) and the element still exists.
    Rejected,
}

/// Classify a mutating call. Only a D-Bus error reply is a refusal, and only
/// while the element still exists (`exists` is asked then, and only then);
/// a missing reply, a transport error or a reply of an unexpected type is
/// "dispatched".
async fn sent_by<T, F, Fut>(r: R2<T>, replied: impl FnOnce(T) -> bool, exists: F) -> Sent
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    match r {
        Ok(v) => Sent::Replied(replied(v)),
        Err(CallError::Gone(_) | CallError::Reply(_)) => {
            if exists().await {
                Sent::Rejected
            } else {
                Sent::Gone
            }
        }
        Err(CallError::Timeout(_) | CallError::Other(_)) => Sent::NoReply,
    }
}

async fn sent<T>(ax: &Ax, obj: &ObjRef, r: R2<T>, replied: impl FnOnce(T) -> bool) -> Sent {
    let exists = || async { matches!(read_states(ax, obj).await, Ok(s) if !s.has(state::DEFUNCT)) };
    sent_by(r, replied, exists).await
}

/// The parts of a result that depend on the action.
struct Done {
    ok: Option<bool>,
    method: String,
    error: Option<String>,
    delivery: Delivery,
    already: Option<bool>,
    /// No reply came: the app is busy (often a modal dialog), skip `post`.
    no_reply: bool,
}

impl Done {
    fn replied(ok: bool, method: impl Into<String>) -> Done {
        Done {
            ok: Some(ok),
            method: method.into(),
            error: None,
            delivery: Delivery::Sent,
            already: None,
            no_reply: false,
        }
    }

    fn dispatched() -> Done {
        Done {
            ok: None,
            method: "dispatched".into(),
            error: None,
            delivery: Delivery::SentUnverified,
            already: None,
            no_reply: true,
        }
    }

    fn unverified(method: impl Into<String>, error: &str) -> Done {
        Done {
            ok: None,
            method: method.into(),
            error: Some(error.into()),
            delivery: Delivery::SentUnverified,
            already: None,
            no_reply: false,
        }
    }

    fn rejected(method: impl Into<String>, error: &str) -> Done {
        Done {
            ok: Some(false),
            method: method.into(),
            error: Some(error.into()),
            delivery: Delivery::Sent,
            already: None,
            no_reply: false,
        }
    }
}

fn unsupported(hint: &str) -> Outcome<ActionResult> {
    Outcome::unavailable(Reason::UnsupportedAction, hint)
}

/// Is the app's toolkit Qt? Unknown counts as not Qt: a wrong guess only
/// means a read-back that does not confirm the goal (`sent_unverified`).
async fn is_qt(ax: &Ax, bus_name: &str) -> bool {
    let root = ObjRef {
        bus: bus_name.to_string(),
        path: ROOT_PATH.into(),
    };
    toolkit_name(ax, &root)
        .await
        .is_some_and(|t| t.to_lowercase().contains("qt"))
}

/// The parent, when it is inside the scoped window and has Selection.
async fn selection_parent(ax: &Ax, obj: &ObjRef, scope: &Scope) -> Option<ObjRef> {
    if obj.path == scope.window_path {
        return None;
    }
    let parent = bus::acc_parent(ax, obj).await.ok()?;
    if parent.is_null() || parent.bus != obj.bus {
        return None;
    }
    read_ifaces(ax, &parent).await.selection.then_some(parent)
}

/// `GetIndexInParent`, revalidated: the parent's child at that index must
/// be this element (a list can change between the two calls).
async fn index_in_parent(ax: &Ax, obj: &ObjRef, parent: &ObjRef) -> Option<i32> {
    let index: i32 = bus::acc_call(ax, obj, ACCESSIBLE, "GetIndexInParent", &())
        .await
        .ok()?;
    if index < 0 {
        return None;
    }
    let child: WireRef = bus::acc_call(ax, parent, ACCESSIBLE, "GetChildAtIndex", &(index,))
        .await
        .ok()?;
    (ObjRef::from_wire(child) == *obj).then_some(index)
}

async fn states_reach(ax: &Ax, obj: &ObjRef, goal: Goal) -> Option<bool> {
    match read_states(ax, obj).await {
        Ok(s) if !s.has(state::DEFUNCT) => Some(goal_reached(goal, &s)),
        _ => None,
    }
}

struct Target<'a> {
    ax: &'a Ax,
    obj: &'a ObjRef,
    scope: &'a Scope,
    role: Role,
    states: States,
    ifaces: &'a Ifaces,
    x11: bool,
}

async fn ensure(t: &Target<'_>, goal: Goal) -> std::result::Result<Done, Outcome<ActionResult>> {
    let (ax, obj) = (t.ax, t.obj);
    let names = if t.ifaces.action {
        let n = read_n_actions(ax, obj).await;
        read_action_names(ax, obj, n).await
    } else {
        Vec::new()
    };
    let reached = goal_reached(goal, &t.states);
    let parent = if goal == Goal::Selected && selectable(&t.states) && !reached {
        selection_parent(ax, obj, t.scope).await
    } else {
        None
    };
    let qt = t.role == Role::ComboBox
        && matches!(goal, Goal::Expanded | Goal::Collapsed)
        && !t.x11
        && !reached
        && is_qt(ax, &obj.bus).await;
    let input = PlanInput {
        role: Some(t.role),
        states: t.states,
        actions: &names,
        component: t.ifaces.component,
        value: t.ifaces.value,
        parent_selection: parent.is_some(),
        qt,
        x11: t.x11,
    };
    let (outcome, method) = match plan(PlanKind::Ensure(goal), &input) {
        Step::NoOp => {
            return Ok(Done {
                ok: Some(true),
                method: "none".into(),
                error: None,
                delivery: Delivery::NotSent,
                already: Some(true),
                no_reply: false,
            });
        }
        Step::Unsupported(hint) => return Err(unsupported(hint)),
        Step::RequiresInput => {
            return Err(Outcome::unavailable(
                Reason::RequiresInput,
                "This Qt combo box opens its list as a separate window on Wayland, which \
                 accessibility cannot reach; click it with the pointer instead.",
            ));
        }
        Step::DoAction(idx) => {
            let (Ok(i), Some(name)) = (i32::try_from(idx), names.get(idx)) else {
                return Err(unsupported("The element has no usable action for this."));
            };
            let r = bus::acc_call::<_, bool>(ax, obj, ACTION, "DoAction", &(i,)).await;
            (
                sent(ax, obj, r, |b| b).await,
                format!("action:{}", name.trim().to_lowercase()),
            )
        }
        Step::SelectChild => {
            let parent = parent.ok_or_else(|| unsupported("The element cannot be selected."))?;
            let Some(index) = index_in_parent(ax, obj, &parent).await else {
                return Err(stale(
                    "The element's position in its list changed while selecting it.",
                ));
            };
            let r =
                bus::acc_call::<_, bool>(ax, &parent, SELECTION, "SelectChild", &(index,)).await;
            (sent(ax, obj, r, |b| b).await, "select_child".into())
        }
        Step::ScrollTo | Step::SetValue => {
            return Err(unsupported("The element cannot be changed this way."));
        }
    };
    let mut done = match outcome {
        Sent::Replied(true) => match read_back(|| states_reach(ax, obj, goal)).await {
            Some(true) => Done::replied(true, method),
            Some(false) => Done::unverified(
                method,
                &format!("the app answered, but the element is not {}", goal.word()),
            ),
            None => Done::unverified(
                method,
                "the app answered, but the element could not be read back",
            ),
        },
        Sent::Replied(false) => Done::rejected(method, "the app refused the action"),
        Sent::Rejected => Done::rejected(method, "the app rejected the call"),
        Sent::NoReply => Done::dispatched(),
        Sent::Gone => return Err(stale_sent("The element disappeared.")),
    };
    done.already = Some(false);
    Ok(done)
}

async fn scroll_to(t: &Target<'_>) -> std::result::Result<Done, Outcome<ActionResult>> {
    /// `AtspiScrollType` ANYWHERE.
    const SCROLL_ANYWHERE: u32 = 6;
    let input = PlanInput {
        role: Some(t.role),
        states: t.states,
        component: t.ifaces.component,
        ..Default::default()
    };
    if let Step::Unsupported(hint) = plan(PlanKind::ScrollTo, &input) {
        return Err(unsupported(hint));
    }
    let r = bus::acc_call::<_, bool>(t.ax, t.obj, COMPONENT, "ScrollTo", &(SCROLL_ANYWHERE,)).await;
    Ok(match sent(t.ax, t.obj, r, |b| b).await {
        Sent::Replied(ok) => Done::replied(ok, "scroll_to"),
        Sent::Rejected => Done::rejected(
            "scroll_to",
            "the app does not support scrolling this element into view",
        ),
        Sent::NoReply => Done::dispatched(),
        Sent::Gone => return Err(stale_sent("The element disappeared.")),
    })
}

async fn set_value(t: &Target<'_>, value: f64) -> std::result::Result<Done, Outcome<ActionResult>> {
    const METHOD: &str = "set_current_value";
    let (ax, obj) = (t.ax, t.obj);
    let input = PlanInput {
        role: Some(t.role),
        states: t.states,
        value: t.ifaces.value,
        ..Default::default()
    };
    if let Step::Unsupported(hint) = plan(PlanKind::SetValue, &input) {
        return Err(unsupported(hint));
    }
    let (min, max, step) = tokio::join!(
        bus::acc_prop::<f64>(ax, obj, VALUE, "MinimumValue"),
        bus::acc_prop::<f64>(ax, obj, VALUE, "MaximumValue"),
        bus::acc_prop::<f64>(ax, obj, VALUE, "MinimumIncrement"),
    );
    let step = step.ok();
    if let Err((min, max)) = check_range(value, min.ok(), max.ok()) {
        let mut u = Unavailable::new(
            Reason::ValueOutOfRange,
            "The value lies outside the control's range; choose a value inside `range`.",
        );
        u.range = Some(ValueRange { min, max });
        return Err(Outcome::Unavailable(u));
    }
    let r = bus::acc_set_prop(
        ax,
        obj,
        VALUE,
        "CurrentValue",
        zbus::zvariant::Value::F64(value),
    )
    .await;
    Ok(match sent(ax, obj, r, |()| true).await {
        Sent::Replied(_) => {
            let check = || async {
                bus::acc_prop::<f64>(ax, obj, VALUE, "CurrentValue")
                    .await
                    .ok()
                    .map(|read| value_matches(read, value, step))
            };
            match read_back(check).await {
                Some(true) => Done::replied(true, METHOD),
                Some(false) => Done::unverified(
                    METHOD,
                    "the app answered, but the read-back does not show the requested value",
                ),
                None => Done::unverified(
                    METHOD,
                    "the app answered, but the value could not be read back",
                ),
            }
        }
        Sent::Rejected => Done::rejected(METHOD, "the app refused the value"),
        Sent::NoReply => Done::dispatched(),
        Sent::Gone => return Err(stale_sent("The element disappeared.")),
    })
}

struct AxEdit<'a> {
    ax: &'a Ax,
    obj: &'a ObjRef,
}

impl EditOps for AxEdit<'_> {
    async fn set_contents(&self, text: &str) -> R2<bool> {
        bus::acc_call(
            self.ax,
            self.obj,
            EDITABLE_TEXT,
            "SetTextContents",
            &(text,),
        )
        .await
    }
    async fn char_count(&self) -> R2<i32> {
        bus::acc_prop(self.ax, self.obj, TEXT, "CharacterCount").await
    }
    async fn get_text(&self, start: i32, end: i32) -> R2<String> {
        bus::acc_call(self.ax, self.obj, TEXT, "GetText", &(start, end)).await
    }
    async fn delete(&self, start: i32, end: i32) -> R2<bool> {
        bus::acc_call(
            self.ax,
            self.obj,
            EDITABLE_TEXT,
            "DeleteText",
            &(start, end),
        )
        .await
    }
    async fn insert(&self, position: i32, text: &str, length: i32) -> R2<bool> {
        bus::acc_call(
            self.ax,
            self.obj,
            EDITABLE_TEXT,
            "InsertText",
            &(position, text, length),
        )
        .await
    }
}

/// [`action`] for a request a bridge built with [`crate::cli::AxActionFlags`]
/// or [`crate::action_input`], including its `--expect-json` check.
pub async fn act(req: &ActionRequest) -> Result<Outcome<ActionResult>> {
    action_checked(
        &req.element_ref,
        &req.action,
        &req.scope,
        req.expect.as_ref(),
        req.x11,
    )
    .await
}

/// Act on an element `ref` from [`find`], inside the `scope` string that
/// the same `find` returned. The ref is re-resolved and checked against the
/// scope first: same unique bus, same peer pid, and a Parent chain (at most
/// 64 steps) that reaches the scoped window.
pub async fn action(
    element_ref: &str,
    action: &Action,
    scope: &str,
) -> Result<Outcome<ActionResult>> {
    action_checked(element_ref, action, scope, None, false).await
}

async fn action_checked(
    element_ref: &str,
    action: &Action,
    scope: &str,
    expect: Option<&Expect>,
    x11: bool,
) -> Result<Outcome<ActionResult>> {
    let obj = ObjRef::parse(element_ref)
        .filter(|r| !r.is_null())
        .ok_or_else(|| err(format!("invalid element ref {element_ref:?}")))?;
    let scope = Scope::parse(scope).ok_or_else(|| err(format!("invalid scope {scope:?}")))?;
    if !same_bus(&scope, &obj) {
        return Ok(with_delivery(out_of_scope()));
    }
    deadline(
        ACTION_DEADLINE,
        "ax-action",
        action_inner(obj, action, scope, expect, x11),
    )
    .await
    .map(with_delivery)
}

async fn action_inner(
    obj: ObjRef,
    action: &Action,
    scope: Scope,
    expect: Option<&Expect>,
    x11: bool,
) -> Result<Outcome<ActionResult>> {
    let a11y = match bus::connect_a11y().await {
        Outcome::Ok(a) => a,
        Outcome::Unavailable(u) => return Ok(Outcome::Unavailable(u)),
    };
    let ax = &a11y.conn;
    if bus::peer_pid(ax, &scope.bus).await != scope.pid {
        return Ok(stale("The app is gone or was restarted."));
    }
    let (states, role, ifaces, name, description, accessible_id) = tokio::join!(
        read_states(ax, &obj),
        read_role(ax, &obj),
        read_ifaces(ax, &obj),
        read_name(ax, &obj),
        read_description(ax, &obj),
        read_accessible_id(ax, &obj)
    );
    let states = match states {
        Ok(s) => s,
        Err(CallError::Gone(_)) => return Ok(stale("The element no longer exists.")),
        Err(e) => return Err(err(format!("read element state: {}", e.message()))),
    };
    if states.has(state::DEFUNCT) {
        return Ok(stale("The element is defunct."));
    }
    match reaches_window(
        &scope,
        &obj,
        |o| async move { bus::acc_parent(ax, &o).await },
    )
    .await
    {
        ScopeCheck::Inside => {}
        ScopeCheck::Outside => return Ok(out_of_scope()),
        ScopeCheck::Gone => return Ok(stale("The element no longer exists.")),
    }
    // An unreadable role is not "unknown" for the expectation: it fails it.
    let role_read = role.as_ref().ok().copied();
    let role = role.unwrap_or(Role::Unknown);
    let inherited = ancestor_taint(ax, &obj, &scope.window_path).await;
    if let Some(expect) = expect {
        let same = role_read.is_some_and(|r| {
            expect_matches(
                expect,
                role_name(r),
                &name,
                accessible_id.as_deref(),
                inherited,
            )
        });
        if !same {
            return Ok(element_changed());
        }
    }
    // Role (password/terminal) and the secret-label heuristic, like find:
    // name, description and `labelled-by` labels. Under an inherited taint
    // the labels change nothing, so they are not read.
    let mut own = NodeFacts {
        role: Some(role),
        name,
        description,
        states,
        n_actions: 0,
        editable_text_iface: ifaces.editable_text,
        text_iface: ifaces.text,
        value_iface: ifaces.value,
        labels: Vec::new(),
    };
    if inherited == Taint::None {
        own.labels = read_labels(ax, &obj, &own).await.names;
    }
    let own_taint = child_taint(Taint::None, &own);
    let taint = if inherited != Taint::None {
        inherited
    } else {
        own_taint
    };
    let any_terminal = inherited == Taint::Terminal || own_taint == Taint::Terminal;
    let any_taint = inherited != Taint::None || own_taint != Taint::None;

    let target = Target {
        ax,
        obj: &obj,
        scope: &scope,
        role,
        states,
        ifaces: &ifaces,
        x11,
    };
    let planned = match action {
        Action::Ensure(goal) => Some(ensure(&target, *goal).await),
        Action::ScrollTo => Some(scroll_to(&target).await),
        Action::SetValue(v) => Some(set_value(&target, *v).await),
        _ => None,
    };
    if let Some(planned) = planned {
        let done = match planned {
            Ok(done) => done,
            Err(answer) => return Ok(answer),
        };
        // After "dispatched" the app is busy (often a modal dialog): skip the read-back.
        let post = if done.no_reply {
            None
        } else {
            post_state(ax, &obj, taint).await
        };
        return Ok(Outcome::Ok(ActionResult {
            ok: done.ok,
            action: action.name().to_string(),
            method: done.method,
            error: done.error,
            post,
            delivery: done.delivery,
            already: done.already,
        }));
    }

    let (ok, method, error): (Option<bool>, String, Option<String>) = match action {
        Action::Click => {
            if !ifaces.action {
                return Ok(Outcome::unavailable(
                    Reason::NoAction,
                    "The element has no accessibility actions; click it by position instead.",
                ));
            }
            let n = read_n_actions(ax, &obj).await;
            let names = read_action_names(ax, &obj, n).await;
            let Some(idx) = pick_click_action(&names) else {
                return Ok(Outcome::Unavailable(
                    Unavailable::new(
                        Reason::NoAction,
                        "The element has no click-like action; click it by position instead.",
                    )
                    .with_candidates(names.into_iter().filter(|n| !n.is_empty()).collect()),
                ));
            };
            let Ok(i) = i32::try_from(idx) else {
                return Ok(Outcome::unavailable(
                    Reason::NoAction,
                    "The element has no usable click-like action; click it by position instead.",
                ));
            };
            match bus::acc_call::<_, bool>(ax, &obj, ACTION, "DoAction", &(i,)).await {
                Ok(ok) => (
                    Some(ok),
                    format!("action:{}", names[idx].to_lowercase()),
                    None,
                ),
                Err(CallError::Timeout(_)) => (None, "dispatched".into(), None),
                Err(CallError::Gone(_)) => return Ok(stale_sent("The element disappeared.")),
                Err(CallError::Reply(m) | CallError::Other(m)) => {
                    return Err(err(format!("DoAction: {m}")));
                }
            }
        }
        Action::Focus => {
            if !ifaces.component {
                return Ok(Outcome::unavailable(
                    Reason::NoAction,
                    "The element cannot take keyboard focus.",
                ));
            }
            match bus::acc_call::<_, bool>(ax, &obj, COMPONENT, "GrabFocus", &()).await {
                Ok(ok) => (Some(ok), "grab_focus".into(), None),
                Err(CallError::Timeout(_)) => (None, "dispatched".into(), None),
                Err(CallError::Gone(_)) => return Ok(stale_sent("The element disappeared.")),
                Err(CallError::Reply(m) | CallError::Other(m)) => {
                    return Err(err(format!("GrabFocus: {m}")));
                }
            }
        }
        Action::SetText(text) => {
            let editable = ifaces.editable_text
                && states.has(state::EDITABLE)
                && !states.has(state::READ_ONLY)
                && !any_terminal;
            if !editable {
                return Ok(Outcome::unavailable(
                    Reason::NotEditable,
                    "Only editable text fields accept text; target a text field.",
                ));
            }
            let edit = AxEdit { ax, obj: &obj };
            match set_text_with(&edit, text, !any_taint).await {
                Ok(o) => (o.ok, o.method.to_string(), o.error),
                Err(CallError::Gone(_)) => return Ok(stale_sent("The element disappeared.")),
                Err(e) => return Err(err(format!("set_text: {}", e.message()))),
            }
        }
        Action::Ensure(_) | Action::ScrollTo | Action::SetValue(_) => {
            return Err(err("planned action fell through"));
        }
    };
    // After "dispatched" the app is busy (often a modal dialog): skip the read-back.
    let post = if ok.is_some() {
        post_state(ax, &obj, taint).await
    } else {
        None
    };
    Ok(Outcome::Ok(ActionResult {
        ok,
        action: action.name().to_string(),
        method,
        error,
        post,
        delivery: Delivery::of_reply(ok),
        already: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_targets_are_labelled_by_only_capped_and_never_self_or_null() {
        // AT-SPI numbering, as `GetRelationSet` reports it (not ATK's 4).
        assert_eq!(LABELLED_BY, 2);
        let wire = |bus: &str, path: &str| -> WireRef {
            (
                bus.to_string(),
                zbus::zvariant::OwnedObjectPath::try_from(path).unwrap(),
            )
        };
        let own = ObjRef {
            bus: ":1.2".into(),
            path: "/a/1".into(),
        };
        let relations: Vec<WireRelation> = vec![
            (1, vec![wire(":1.2", "/a/label_for")]),
            (
                LABELLED_BY,
                vec![
                    wire(":1.2", "/a/l1"),
                    wire(":1.2", "/org/a11y/atspi/null"),
                    wire("", "/a/l2"),
                    wire(":1.2", "/a/1"),
                    wire(":1.7", "/b/l3"),
                ],
            ),
            (3, vec![wire(":1.2", "/a/controller")]),
            (
                LABELLED_BY,
                vec![
                    wire(":1.2", "/a/l4"),
                    wire(":1.2", "/a/l5"),
                    wire(":1.2", "/a/l6"),
                ],
            ),
        ];
        let targets: Vec<String> = label_targets(relations, &own)
            .iter()
            .map(ObjRef::id)
            .collect();
        // Another bus name is kept; the cap keeps the first four.
        assert_eq!(walk::MAX_LABEL_TARGETS, 4);
        assert_eq!(
            targets,
            [":1.2/a/l1", ":1.7/b/l3", ":1.2/a/l4", ":1.2/a/l5"]
        );
        assert!(label_targets(Vec::new(), &own).is_empty());
        assert!(label_targets(vec![(1, vec![wire(":1.2", "/a/l1")])], &own).is_empty());
    }

    fn app(name: &str, pid: Option<u32>) -> AppRoot {
        AppRoot {
            obj: ObjRef {
                bus: ":1.1".into(),
                path: "/".into(),
            },
            name: name.into(),
            pid,
        }
    }

    #[test]
    fn window_ref_needs_root_parent_showing_and_live() {
        let root = ObjRef {
            bus: ":1.4".into(),
            path: ROOT_PATH.into(),
        };
        let showing = Ok(States::from_bits(&[state::SHOWING]));
        assert!(accept_window_ref(&Ok(root.clone()), &root, &showing));
        let other_parent = Ok(ObjRef {
            bus: ":1.4".into(),
            path: "/org/a11y/atspi/accessible/9".into(),
        });
        assert!(!accept_window_ref(&other_parent, &root, &showing));
        let other_bus = Ok(ObjRef {
            bus: ":1.5".into(),
            path: ROOT_PATH.into(),
        });
        assert!(!accept_window_ref(&other_bus, &root, &showing));
        assert!(!accept_window_ref(
            &Err(CallError::Gone("x".into())),
            &root,
            &showing
        ));
        assert!(!accept_window_ref(
            &Ok(root.clone()),
            &root,
            &Ok(States::from_bits(&[]))
        ));
        assert!(!accept_window_ref(
            &Ok(root.clone()),
            &root,
            &Ok(States::from_bits(&[state::SHOWING, state::DEFUNCT]))
        ));
        assert!(!accept_window_ref(
            &Ok(root.clone()),
            &root,
            &Err(CallError::Timeout("t".into()))
        ));
    }

    #[test]
    fn delivery_on_every_action_answer() {
        let d = |o: Outcome<ActionResult>| match with_delivery(o) {
            Outcome::Unavailable(u) => u.delivery,
            Outcome::Ok(r) => Some(r.delivery),
        };
        assert_eq!(d(out_of_scope()), Some(Delivery::NotSent));
        assert_eq!(d(stale("x")), Some(Delivery::NotSent));
        assert_eq!(d(element_changed()), Some(Delivery::NotSent));
        assert_eq!(d(stale_sent("x")), Some(Delivery::SentUnverified));
        assert_eq!(Delivery::of_reply(Some(true)), Delivery::Sent);
        assert_eq!(Delivery::of_reply(Some(false)), Delivery::Sent);
        assert_eq!(Delivery::of_reply(None), Delivery::SentUnverified);
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn sent_is_rejected_only_for_an_error_reply_of_a_live_element() {
        let run = |r: R2<bool>, exists: bool| block_on(sent_by(r, |b| b, || async move { exists }));
        assert_eq!(run(Ok(true), true), Sent::Replied(true));
        assert_eq!(run(Ok(false), true), Sent::Replied(false));
        // No reply: dispatched, whatever the element does.
        for exists in [true, false] {
            assert_eq!(
                run(Err(CallError::Timeout("t".into())), exists),
                Sent::NoReply
            );
            assert_eq!(
                run(Err(CallError::Other("io".into())), exists),
                Sent::NoReply
            );
        }
        // An error reply: refused while the element exists, else it vanished.
        assert_eq!(run(Err(CallError::Reply("e".into())), true), Sent::Rejected);
        assert_eq!(run(Err(CallError::Reply("e".into())), false), Sent::Gone);
        assert_eq!(run(Err(CallError::Gone("g".into())), true), Sent::Rejected);
        assert_eq!(run(Err(CallError::Gone("g".into())), false), Sent::Gone);
        // The existence read is made only for error replies.
        let asked = std::cell::Cell::new(false);
        let probe = || async {
            asked.set(true);
            true
        };
        block_on(sent_by(
            Err::<bool, _>(CallError::Timeout("t".into())),
            |b| b,
            probe,
        ));
        assert!(!asked.get());
    }

    #[test]
    fn pid_split_happens_before_names() {
        let apps = vec![app("", Some(10)), app("", Some(20)), app("", None)];
        let (hit, rest) = split_by_pid(apps, Some(20));
        assert_eq!(hit.len(), 1);
        assert_eq!(rest.len(), 2);
        let (hit, rest) = split_by_pid(vec![app("", Some(10))], None);
        assert!(hit.is_empty() && rest.len() == 1);
    }

    #[test]
    fn name_match_never_selects_every_app() {
        let apps = || vec![app("mousepad", Some(10)), app("kate", Some(20))];
        // Title only: no app is selected (no titles of unrelated apps leak).
        let (sel, _) = match_by_name(
            apps(),
            &WindowHint {
                title: Some("Secret plans".into()),
                ..Default::default()
            },
        );
        assert!(sel.is_empty());
        let (sel, how) = match_by_name(
            apps(),
            &WindowHint {
                app_id: Some("org.kde.kate".into()),
                ..Default::default()
            },
        );
        assert_eq!(sel.len(), 1);
        assert_eq!(how, MatchedBy::AppId);
        let (sel, how) = match_by_name(
            apps(),
            &WindowHint {
                wm_class: Some("Mousepad".into()),
                ..Default::default()
            },
        );
        assert_eq!(sel[0].name, "mousepad");
        assert_eq!(how, MatchedBy::Name);
    }
}
