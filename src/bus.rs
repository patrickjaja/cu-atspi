//! Raw zbus access to the session bus and the accessibility bus.
//!
//! No proxies with property caching (they add match rules per object), no
//! atspi-connection (its p2p enumeration aborts on one confined peer), no
//! CLI tools. Every call is bounded by a timeout.

use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::Connection;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

use crate::guard::{ScreenReaderSignals, find_screen_reader_process, own_uid};
use crate::types::{Outcome, Reason};

pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PORTAL_TIMEOUT: Duration = Duration::from_millis(700);

pub(crate) const A11Y_BUS_NAME: &str = "org.a11y.Bus";
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const A11Y_STATUS_IFACE: &str = "org.a11y.Status";

pub(crate) const REGISTRY: &str = "org.a11y.atspi.Registry";
pub(crate) const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub(crate) const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub(crate) const ACTION: &str = "org.a11y.atspi.Action";
pub(crate) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(crate) const TEXT: &str = "org.a11y.atspi.Text";
pub(crate) const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
pub(crate) const VALUE: &str = "org.a11y.atspi.Value";
pub(crate) const APPLICATION: &str = "org.a11y.atspi.Application";
pub(crate) const SELECTION: &str = "org.a11y.atspi.Selection";

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// A failed call: the object/peer is gone (stale), or something else.
#[derive(Debug, Clone)]
pub(crate) enum CallError {
    Gone(String),
    /// No reply within [`CALL_TIMEOUT`]. A modal dialog opened by `DoAction`
    /// blocks the toolkit's reply, so for actions this means "dispatched".
    Timeout(String),
    /// The peer answered with a D-Bus error reply that is not a "gone" one
    /// (a refused write, an unsupported call).
    Reply(String),
    /// Anything else: transport errors, a reply of an unexpected type.
    Other(String),
}

impl CallError {
    pub(crate) fn message(&self) -> &str {
        match self {
            CallError::Gone(m)
            | CallError::Timeout(m)
            | CallError::Reply(m)
            | CallError::Other(m) => m,
        }
    }
}

/// Error names that mean "no reply came", not "the peer refused".
const NO_REPLY: &[&str] = &[
    "org.freedesktop.DBus.Error.NoReply",
    "org.freedesktop.DBus.Error.TimedOut",
];

fn classify(err: zbus::Error) -> CallError {
    const GONE: &[&str] = &[
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownInterface",
    ];
    let gone = match &err {
        zbus::Error::MethodError(name, _, _) => GONE.contains(&name.as_str()),
        zbus::Error::FDO(fdo) => matches!(
            **fdo,
            zbus::fdo::Error::ServiceUnknown(_)
                | zbus::fdo::Error::NameHasNoOwner(_)
                | zbus::fdo::Error::UnknownObject(_)
                | zbus::fdo::Error::UnknownMethod(_)
                | zbus::fdo::Error::UnknownInterface(_)
        ),
        _ => false,
    };
    // The connection's own `method_timeout` (same length as our outer
    // timeout) often fires first, as an I/O error of kind `TimedOut`.
    let timed_out = match &err {
        zbus::Error::InputOutput(io) => io.kind() == std::io::ErrorKind::TimedOut,
        zbus::Error::MethodError(name, _, _) => NO_REPLY.contains(&name.as_str()),
        zbus::Error::FDO(fdo) => matches!(
            **fdo,
            zbus::fdo::Error::NoReply(_) | zbus::fdo::Error::TimedOut(_)
        ),
        _ => false,
    };
    let reply = matches!(&err, zbus::Error::MethodError(..) | zbus::Error::FDO(_));
    if gone {
        CallError::Gone(err.to_string())
    } else if timed_out {
        CallError::Timeout(err.to_string())
    } else if reply {
        CallError::Reply(err.to_string())
    } else {
        CallError::Other(err.to_string())
    }
}

pub(crate) async fn call<B, R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, CallError>
where
    B: Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    let reply = tokio::time::timeout(
        CALL_TIMEOUT,
        conn.call_method(Some(dest), path, Some(iface), method, body),
    )
    .await
    .map_err(|_| CallError::Timeout(format!("{iface}.{method} timed out")))?
    .map_err(classify)?;
    reply.body().deserialize::<R>().map_err(classify)
}

pub(crate) async fn get_prop<R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> Result<R, CallError>
where
    R: TryFrom<OwnedValue>,
{
    let value: OwnedValue = call(conn, dest, path, PROPERTIES, "Get", &(iface, name)).await?;
    R::try_from(value).map_err(|_| CallError::Other(format!("{iface}.{name}: unexpected type")))
}

async fn set_prop(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
    value: Value<'_>,
) -> Result<(), CallError> {
    call::<_, ()>(conn, dest, path, PROPERTIES, "Set", &(iface, name, value)).await
}

pub(crate) async fn session() -> Result<Connection, String> {
    match tokio::time::timeout(CONNECT_TIMEOUT, Connection::session()).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(format!("session bus: {e}")),
        Err(_) => Err("session bus: connect timed out".into()),
    }
}

pub(crate) async fn name_has_owner(conn: &Connection, name: &str) -> Result<bool, CallError> {
    call(
        conn,
        DBUS_NAME,
        DBUS_PATH,
        DBUS_NAME,
        "NameHasOwner",
        &(name,),
    )
    .await
}

pub(crate) async fn activatable(conn: &Connection, name: &str) -> Result<bool, CallError> {
    let names: Vec<String> = call(
        conn,
        DBUS_NAME,
        DBUS_PATH,
        DBUS_NAME,
        "ListActivatableNames",
        &(),
    )
    .await?;
    Ok(names.iter().any(|n| n == name))
}

/// `org.a11y.Bus` presence without activating it: (running, activatable).
pub(crate) async fn a11y_bus_presence(conn: &Connection) -> Result<(bool, bool), CallError> {
    let running = name_has_owner(conn, A11Y_BUS_NAME).await?;
    let can_activate = if running {
        true
    } else {
        activatable(conn, A11Y_BUS_NAME).await?
    };
    Ok((running, can_activate))
}

/// Reading this property activates `org.a11y.Bus` when it is not running.
pub(crate) async fn read_is_enabled(session: &Connection) -> Result<bool, CallError> {
    get_prop(
        session,
        A11Y_BUS_NAME,
        A11Y_BUS_PATH,
        A11Y_STATUS_IFACE,
        "IsEnabled",
    )
    .await
}

pub(crate) async fn write_is_enabled(session: &Connection, value: bool) -> Result<(), CallError> {
    set_prop(
        session,
        A11Y_BUS_NAME,
        A11Y_BUS_PATH,
        A11Y_STATUS_IFACE,
        "IsEnabled",
        Value::from(value),
    )
    .await
}

/// `ScreenReaderEnabled`, read only (at-spi2-core >= 2.62 dropped it: `None`).
async fn read_screen_reader_property(session: &Connection) -> Option<bool> {
    get_prop(
        session,
        A11Y_BUS_NAME,
        A11Y_BUS_PATH,
        A11Y_STATUS_IFACE,
        "ScreenReaderEnabled",
    )
    .await
    .ok()
}

fn unwrap_bool(value: &Value<'_>) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Value(inner) => unwrap_bool(inner),
        _ => None,
    }
}

/// GNOME's `screen-reader-enabled` through the settings portal, only when the
/// portal is already running (never activate it: that can take seconds).
async fn read_desktop_screen_reader_setting(session: &Connection) -> Option<bool> {
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    const NS: &str = "org.gnome.desktop.a11y.applications";
    const KEY: &str = "screen-reader-enabled";
    if !name_has_owner(session, PORTAL).await.ok()? {
        return None;
    }
    let read = async {
        if let Ok(v) =
            call::<_, OwnedValue>(session, PORTAL, PATH, SETTINGS, "ReadOne", &(NS, KEY)).await
        {
            return unwrap_bool(&v);
        }
        let v: OwnedValue = call(session, PORTAL, PATH, SETTINGS, "Read", &(NS, KEY))
            .await
            .ok()?;
        unwrap_bool(&v)
    };
    tokio::time::timeout(PORTAL_TIMEOUT, read).await.ok()?
}

pub(crate) fn screen_reader_process() -> Option<String> {
    find_screen_reader_process(std::path::Path::new("/proc"), own_uid()?)
}

/// All screen-reader signals. `bus_running` gates the property read (reading
/// it would otherwise activate the a11y bus launcher).
pub(crate) async fn screen_reader_signals(
    session: Option<&Connection>,
    bus_running: bool,
) -> ScreenReaderSignals {
    let process = screen_reader_process();
    let (property, desktop_setting) = match session {
        Some(conn) => {
            let property = async {
                if bus_running {
                    read_screen_reader_property(conn).await
                } else {
                    None
                }
            };
            tokio::join!(property, read_desktop_screen_reader_setting(conn))
        }
        None => (None, None),
    };
    ScreenReaderSignals {
        property,
        desktop_setting,
        process,
    }
}

/// The accessibility bus connection plus a semaphore that bounds the number
/// of calls in flight for one operation, however the callers nest.
pub(crate) struct Ax {
    pub conn: Connection,
    sem: tokio::sync::Semaphore,
}

/// Calls in flight on the a11y bus per operation.
pub(crate) const MAX_IN_FLIGHT: usize = 32;

impl Ax {
    pub(crate) fn new(conn: Connection) -> Ax {
        Ax {
            conn,
            sem: tokio::sync::Semaphore::new(MAX_IN_FLIGHT),
        }
    }

    async fn permit(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.sem.acquire().await.ok()
    }
}

/// A live connection to the accessibility bus (plus the session bus it came from).
pub(crate) struct A11y {
    pub session: Connection,
    pub conn: Ax,
}

pub(crate) const NO_BUS_HINT: &str = "The desktop accessibility bus (at-spi2-core, \
org.a11y.Bus) is not available in this session. Install at-spi2-core or use screenshots.";

/// Session bus -> `org.a11y.Bus.GetAddress` -> a11y bus. Missing pieces are `no_atspi_bus`.
pub(crate) async fn connect_a11y() -> Outcome<A11y> {
    let session = match session().await {
        Ok(s) => s,
        Err(e) => return Outcome::unavailable(Reason::NoAtspiBus, format!("{NO_BUS_HINT} ({e})")),
    };
    let address: String = match call(
        &session,
        A11Y_BUS_NAME,
        A11Y_BUS_PATH,
        A11Y_BUS_NAME,
        "GetAddress",
        &(),
    )
    .await
    {
        Ok(a) => a,
        Err(e) => {
            return Outcome::unavailable(
                Reason::NoAtspiBus,
                format!("{NO_BUS_HINT} ({})", e.message()),
            );
        }
    };
    let build = async {
        zbus::connection::Builder::address(address.as_str())?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .await
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, build).await {
        Ok(Ok(conn)) => Outcome::Ok(A11y {
            session,
            conn: Ax::new(conn),
        }),
        Ok(Err(e)) => Outcome::unavailable(
            Reason::NoAtspiBus,
            format!("{NO_BUS_HINT} (connect to {address}: {e})"),
        ),
        Err(_) => Outcome::unavailable(
            Reason::NoAtspiBus,
            format!("{NO_BUS_HINT} (connect to the accessibility bus timed out)"),
        ),
    }
}

/// An object on the a11y bus: unique bus name + object path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjRef {
    pub bus: String,
    pub path: String,
}

impl ObjRef {
    pub(crate) fn id(&self) -> String {
        format!("{}{}", self.bus, self.path)
    }

    /// Parse `:1.42/org/a11y/atspi/accessible/17`.
    pub(crate) fn parse(id: &str) -> Option<ObjRef> {
        let slash = id.find('/')?;
        let (bus, path) = id.split_at(slash);
        let bus_ok = bus.len() > 1
            && bus
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-'));
        let path_ok = path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_'))
            && !path.contains("//")
            && (path == "/" || !path.ends_with('/'));
        (bus_ok && path_ok).then(|| ObjRef {
            bus: bus.to_string(),
            path: path.to_string(),
        })
    }

    /// AT-SPI's null reference (`/org/a11y/atspi/null`) or an empty bus name.
    pub(crate) fn is_null(&self) -> bool {
        self.bus.is_empty() || self.path == "/org/a11y/atspi/null"
    }

    pub(crate) fn from_wire((bus, path): (String, OwnedObjectPath)) -> ObjRef {
        ObjRef {
            bus,
            path: path.as_str().to_string(),
        }
    }
}

pub(crate) type WireRef = (String, OwnedObjectPath);

pub(crate) async fn acc_call<B, R>(
    ax: &Ax,
    obj: &ObjRef,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, CallError>
where
    B: Serialize + DynamicType,
    R: DeserializeOwned + Type,
{
    let _permit = ax.permit().await;
    call(&ax.conn, &obj.bus, &obj.path, iface, method, body).await
}

pub(crate) async fn acc_prop<R: TryFrom<OwnedValue>>(
    ax: &Ax,
    obj: &ObjRef,
    iface: &str,
    name: &str,
) -> Result<R, CallError> {
    let _permit = ax.permit().await;
    get_prop(&ax.conn, &obj.bus, &obj.path, iface, name).await
}

/// Write a property of an a11y object (`org.freedesktop.DBus.Properties.Set`).
pub(crate) async fn acc_set_prop(
    ax: &Ax,
    obj: &ObjRef,
    iface: &str,
    name: &str,
    value: Value<'_>,
) -> Result<(), CallError> {
    let _permit = ax.permit().await;
    set_prop(&ax.conn, &obj.bus, &obj.path, iface, name, value).await
}

/// `Accessible.Parent` (a `(so)` reference).
pub(crate) async fn acc_parent(ax: &Ax, obj: &ObjRef) -> Result<ObjRef, CallError> {
    let _permit = ax.permit().await;
    let value: OwnedValue = call(
        &ax.conn,
        &obj.bus,
        &obj.path,
        PROPERTIES,
        "Get",
        &(ACCESSIBLE, "Parent"),
    )
    .await?;
    let bad = || CallError::Other("Accessible.Parent: unexpected type".into());
    let Value::Structure(st) = &*value else {
        return Err(bad());
    };
    match st.fields() {
        [Value::Str(bus), Value::ObjectPath(path)] => Ok(ObjRef {
            bus: bus.to_string(),
            path: path.to_string(),
        }),
        _ => Err(bad()),
    }
}

/// Pid of the peer owning `bus` on the a11y bus. `GetConnectionCredentials`
/// first: the dbus-broker a11y bus that at-spi2-core 2.62 spawns answers
/// `GetConnectionUnixProcessId` with "Invalid method call".
pub(crate) async fn peer_pid(ax: &Ax, bus: &str) -> Option<u32> {
    let _permit = ax.permit().await;
    let conn = &ax.conn;
    let creds: Result<std::collections::HashMap<String, OwnedValue>, _> = call(
        conn,
        DBUS_NAME,
        DBUS_PATH,
        DBUS_NAME,
        "GetConnectionCredentials",
        &(bus,),
    )
    .await;
    if let Some(pid) = creds
        .ok()
        .and_then(|mut c| c.remove("ProcessID"))
        .and_then(|v| u32::try_from(v).ok())
    {
        return Some(pid);
    }
    call(
        conn,
        DBUS_NAME,
        DBUS_PATH,
        DBUS_NAME,
        "GetConnectionUnixProcessId",
        &(bus,),
    )
    .await
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_reply(name: &str) -> zbus::Error {
        let call = zbus::message::Message::method_call("/", "Get")
            .unwrap()
            .destination(":1.2")
            .unwrap()
            .build(&())
            .unwrap();
        zbus::message::Message::error(&call.header(), name)
            .unwrap()
            .build(&("detail",))
            .unwrap()
            .into()
    }

    #[test]
    fn classify_no_reply_as_timeout() {
        let io = zbus::Error::InputOutput(std::sync::Arc::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out",
        )));
        assert!(matches!(classify(io), CallError::Timeout(_)));
        assert!(matches!(
            classify(error_reply("org.freedesktop.DBus.Error.NoReply")),
            CallError::Timeout(_)
        ));
        assert!(matches!(
            classify(zbus::Error::FDO(Box::new(zbus::fdo::Error::TimedOut(
                "t".into()
            )))),
            CallError::Timeout(_)
        ));
    }

    #[test]
    fn classify_error_replies_and_the_rest() {
        assert!(matches!(
            classify(error_reply("org.freedesktop.DBus.Error.UnknownObject")),
            CallError::Gone(_)
        ));
        assert!(matches!(
            classify(error_reply("org.freedesktop.DBus.Error.Failed")),
            CallError::Reply(_)
        ));
        assert!(matches!(
            classify(error_reply(
                "org.gtk.GDBus.UnmappedGError.Quark._g_2dio_2derror_2dquark.Code21"
            )),
            CallError::Reply(_)
        ));
        assert!(matches!(
            classify(zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied(
                "no".into()
            )))),
            CallError::Reply(_)
        ));
        let broken = zbus::Error::InputOutput(std::sync::Arc::new(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "closed",
        )));
        assert!(matches!(classify(broken), CallError::Other(_)));
        assert!(matches!(
            classify(zbus::Error::InvalidReply),
            CallError::Other(_)
        ));
    }

    #[test]
    fn ref_round_trip_and_validation() {
        let r = ObjRef::parse(":1.42/org/a11y/atspi/accessible/17").unwrap();
        assert_eq!(r.bus, ":1.42");
        assert_eq!(r.path, "/org/a11y/atspi/accessible/17");
        assert_eq!(r.id(), ":1.42/org/a11y/atspi/accessible/17");
        assert!(ObjRef::parse(":1.42").is_none());
        assert!(ObjRef::parse("/org/a11y").is_none());
        assert!(ObjRef::parse(":1.42/org//x").is_none());
        assert!(ObjRef::parse(":1.42/org/x/").is_none());
        assert!(ObjRef::parse(":1.4 2/org/x").is_none());
        assert!(
            ObjRef::parse(":1.42/org/a11y/atspi/null")
                .unwrap()
                .is_null()
        );
    }
}
