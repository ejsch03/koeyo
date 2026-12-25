//! The desktop's portal, which asks the user what to share and whether someone may control it, and
//! keeps the screens on. All desktops have the same one, and it's there for apps in a sandbox, too.
//!
//! Nobody but the desktop knows of other apps' windows on Wayland. So it's the desktop that shows
//! them, and all that koeyo gets is what the user chose: something in PipeWire (see
//! [`super::pipewire`]).

use crate::lock;
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
    },
    thread,
};
use zbus::{
    Message,
    blocking::{Connection, Proxy},
    zvariant::{self, ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

const NAME: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
const INHIBIT: &str = "org.freedesktop.portal.Inhibit";
const BACKGROUND: &str = "org.freedesktop.portal.Background";
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

type Answers = HashMap<String, OwnedValue>;
type Options<'a> = HashMap<&'a str, Value<'a>>;

/// What the user may choose from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Screen,
    Window,
}

/// Something that the user allowed, until this is dropped.
struct Allowed {
    /// It has one of its own: if koeyo ends, so does this.
    connection: Connection,
    path: OwnedObjectPath,
    closed: Arc<AtomicBool>,
}

impl Allowed {
    /// Nothing is allowed yet: that's what the user is asked then.
    fn new(connection: Connection, portal: &Proxy<'_>) -> Result<Self> {
        let options = HashMap::from([("session_handle_token", Value::from(token()))]);
        let created = request(&connection, portal, "CreateSession", None, options)?;
        let created = created.context("the desktop doesn't allow it")?;
        let path = text(&created, "session_handle").context("the desktop gave no session")?;
        let path = OwnedObjectPath::try_from(path)?;
        Ok(Self {
            closed: closes(&connection, &path)?,
            connection,
            path,
        })
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for Allowed {
    fn drop(&mut self) {
        let (connection, path) = (self.connection.clone(), self.path.clone());
        // (The desktop may take its time.)
        let _ = thread::Builder::new().spawn(move || {
            if let Ok(session) = Proxy::new(&connection, NAME, path, SESSION) {
                let _ = session.call_method("Close", &());
            }
            let _ = connection.close();
        });
    }
}

/// Something that the user chose to share. The desktop shows that it's shared until this is
/// dropped.
pub struct Session {
    allowed: Allowed,
    /// What it is in PipeWire.
    pub node: u32,
    /// Where it is among the screens, if it's one, and how large, as far as the desktop tells.
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    /// What the desktop calls it for those who control it, if it says.
    pub name: Option<String>,
    /// Whether a viewer may be let control it, if the user allows that.
    pub can_be_controlled: bool,
    /// Whether the pointer shows on it, and how far across it that is, from 0 to 65535. That's
    /// only known while it's captured, and if the desktop doesn't draw it into the pictures.
    pub pointer: Mutex<Option<(bool, (u16, u16))>>,
}

impl Session {
    /// Asks the user what to share, and waits for that. `None` if they'd rather not.
    pub fn ask(kind: Kind) -> Result<Option<Self>> {
        let connection = connect()?;
        let portal = portal(&connection, SCREEN_CAST)?;
        let version: u32 = portal
            .get_property("version")
            .context("this desktop has no way to share screens")?;
        let kinds: u32 = portal.get_property("AvailableSourceTypes")?;
        // What the portal calls them.
        let wanted = match kind {
            Kind::Screen => 1,
            Kind::Window => 2,
        };
        ensure!(kinds & wanted != 0, "this desktop doesn't share those");
        let pointers: u32 = match version {
            0 | 1 => 1,
            _ => portal.get_property("AvailableCursorModes")?,
        };

        // (Nobody knows where windows are, so what's done with those can't be done for others.)
        let can_be_controlled = kind == Kind::Screen && has_control(&connection);
        let allowed = Allowed::new(connection.clone(), &portal)?;
        let connection = &connection;
        let mut options = HashMap::from([
            ("types", Value::from(wanted)),
            ("multiple", Value::from(false)),
        ]);
        // The pointer is drawn into the picture, if the desktop does that. But who controls it
        // has to know whether there's one: then the desktop tells of it instead.
        const DRAWN: u32 = 2;
        const TOLD: u32 = 4;
        let ways = [(TOLD, can_be_controlled), (DRAWN, true)];
        let way = ways.iter().find(|(way, fits)| *fits && pointers & way != 0);
        if let Some((way, _)) = way {
            options.insert("cursor_mode", Value::from(*way));
        }
        let path = Some(&allowed.path);
        if request(connection, &portal, "SelectSources", path, options)?.is_none() {
            return Ok(None);
        }
        let Some(started) = request(connection, &portal, "Start", path, Options::new())? else {
            return Ok(None);
        };
        let streams = started
            .get("streams")
            .context("the desktop shares nothing")?;
        let streams: Vec<(u32, Answers)> = streams.try_clone()?.try_into()?;
        let (node, about) = streams.into_iter().next().context("nothing was chosen")?;
        let pair = |name| <(i32, i32)>::try_from(about.get(name)?.try_clone().ok()?).ok();
        Ok(Some(Self {
            allowed,
            node,
            position: pair("position"),
            size: pair("size"),
            name: text(&about, "mapping_id"),
            can_be_controlled,
            pointer: Mutex::default(),
        }))
    }

    /// The way to PipeWire, where only this is to be found.
    pub fn open(&self) -> Result<OwnedFd> {
        let Allowed {
            connection, path, ..
        } = &self.allowed;
        let portal = portal(connection, SCREEN_CAST)?;
        let fd: zvariant::OwnedFd = portal
            .call("OpenPipeWireRemote", &(path, Options::new()))
            .context("opening what's shared")?;
        Ok(fd.into())
    }

    /// Whether the desktop ended it: the window is gone, or the user had it end.
    pub fn is_closed(&self) -> bool {
        self.allowed.is_closed()
    }
}

/// What the desktop has of [`Control`]: since version 2, there's a way that all desktops share.
fn has_control(connection: &Connection) -> bool {
    let about = |name| {
        let portal = portal(connection, REMOTE_DESKTOP).ok()?;
        portal.get_property::<u32>(name).ok()
    };
    about("version").is_some_and(|version| version >= 2)
        && about("AvailableDeviceTypes").is_some_and(|there| there & Control::DEVICES != 0)
}

/// The user allowed that the mouse and keyboard are used for them. The desktop shows that until
/// this is dropped.
pub struct Control(Allowed);

impl Control {
    /// Keyboards and mice, as the portal has it.
    const DEVICES: u32 = 1 | 2;

    /// Asks the user, and waits for that. `None` if they'd rather not. It ends once the
    /// connection closes, as does the question. What comes with it is where to send what's done.
    pub fn ask(connection: Connection) -> Result<Option<(Self, OwnedFd)>> {
        let portal = portal(&connection, REMOTE_DESKTOP)?;
        let allowed = Allowed::new(connection.clone(), &portal)?;
        let path = Some(&allowed.path);
        let options = Options::from([("types", Value::from(Self::DEVICES))]);
        if request(&connection, &portal, "SelectDevices", path, options)?.is_none() {
            return Ok(None);
        }
        let Some(started) = request(&connection, &portal, "Start", path, Options::new())? else {
            return Ok(None);
        };
        let devices = started.get("devices").and_then(|it| u32::try_from(it).ok());
        if devices.is_some_and(|devices| devices & Self::DEVICES == 0) {
            return Ok(None);
        }
        let fd: zvariant::OwnedFd = portal
            .call("ConnectToEIS", &(&allowed.path, Options::new()))
            .context("reaching the mouse and keyboard")?;
        Ok(Some((Self(allowed), fd.into())))
    }

    /// Whether the desktop ended it, as the user may have it do.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// Has the desktop call `pressed` whenever some keys are pressed, whatever app is in front. (The
/// first time, it asks the user whether they may be those.) It returns once the connection closes.
pub fn listen_for(
    connection: Connection,
    (id, what, keys): (&str, &str, &str),
    pressed: impl Fn(),
) -> Result<()> {
    let portal = portal(&connection, SHORTCUTS)?;
    let mut told = portal.receive_signal("Activated")?;
    let allowed = Allowed::new(connection.clone(), &portal)?;
    let about = Options::from([
        ("description", Value::from(what)),
        ("preferred_trigger", Value::from(keys)),
    ]);
    // (Not as the others are asked: these come before what else there is to say.)
    let answer = answered(&connection, "BindShortcuts", |options| {
        let all = [(id, &about)];
        portal.call_method("BindShortcuts", &(&allowed.path, &all[..], "", options))
    })?;
    ensure!(answer.is_some(), "the user would rather not");
    for told in &mut told {
        let told = told.body();
        // (Which session it's of, and which keys.)
        let told = told.deserialize::<(OwnedObjectPath, String, u64, Answers)>();
        if told.is_ok_and(|(session, which, ..)| session == allowed.path && which == id) {
            pressed();
        }
    }
    Ok(())
}

/// What the user chose, by the numbers that [`crate::capture::Target`] has for it.
static CHOSEN: Mutex<Vec<(isize, Arc<Session>)>> = Mutex::new(Vec::new());

/// Keeps it, until it's [let go](forget).
pub fn keep(session: Session) -> isize {
    static NEXT: AtomicIsize = AtomicIsize::new(1);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    lock(&CHOSEN).push((number, Arc::new(session)));
    number
}

pub fn find(number: isize) -> Option<Arc<Session>> {
    let chosen = lock(&CHOSEN);
    let (_, session) = chosen.iter().find(|(kept, _)| *kept == number)?;
    Some(session.clone())
}

pub fn forget(number: isize) {
    lock(&CHOSEN).retain(|(kept, _)| *kept != number);
}

/// While there's one, the screens stay on.
pub struct Awake(Connection);

impl Awake {
    pub fn new() -> Result<Self> {
        /// The screens don't go dark, that is.
        const IDLE: u32 = 8;
        let connection = connect()?;
        let options = Options::from([("reason", Value::from("A screen is shared"))]);
        portal(&connection, INHIBIT)?.call_method("Inhibit", &("", IDLE, options))?;
        Ok(Self(connection))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // That ends it.
        let _ = self.0.clone().close();
    }
}

/// Has the desktop start an app in a sandbox with that command whenever the user logs in to the
/// computer, or not anymore. Returns whether it does, as the user may be asked.
pub fn open_at_start(command: Option<&[&str]>) -> Result<bool> {
    let connection = connect()?;
    let mut options = Options::from([
        ("reason", Value::from("To open when the computer starts")),
        ("autostart", Value::from(command.is_some())),
    ]);
    if let Some(command) = command {
        options.insert("commandline", Value::from(command));
    }
    let portal = portal(&connection, BACKGROUND)?;
    let done = request(&connection, &portal, "RequestBackground", None, options)?;
    let opens = done.as_ref().and_then(|done| done.get("autostart"));
    Ok(opens.is_some_and(|opens| bool::try_from(opens).unwrap_or(false)))
}

/// The way to the portal, for as long as what's asked for is to last.
pub fn connect() -> Result<Connection> {
    /// What koeyo is known by, once it's installed.
    const APP: &str = "com.rustychads.koeyo";
    let connection = Connection::session().context("there's no desktop to ask")?;
    // It says who's asking then, and knows us again. (In a sandbox, it does by itself, and if
    // koeyo wasn't installed, or the desktop is an older one, it can't.)
    let registry = "org.freedesktop.host.portal.Registry";
    let known = portal(&connection, registry)
        .and_then(|portal| Ok(portal.call_method("Register", &(APP, Options::new()))?));
    if let Err(e) = known {
        tracing::debug!("the desktop doesn't know who's asking: {e:#}");
    }
    Ok(connection)
}

fn portal<'a>(connection: &Connection, interface: &'a str) -> Result<Proxy<'a>> {
    Ok(Proxy::new(connection, NAME, PATH, interface)?)
}

fn text(answers: &Answers, name: &str) -> Option<String> {
    String::try_from(answers.get(name)?.try_clone().ok()?).ok()
}

/// A name for something that nothing else has.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("koeyo{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Asks the portal for something, and waits until the user has answered. `None` if they'd rather
/// not.
fn request(
    connection: &Connection,
    portal: &Proxy<'_>,
    what: &str,
    session: Option<&OwnedObjectPath>,
    asked: Options<'_>,
) -> Result<Option<Answers>> {
    answered(connection, what, |mut options| {
        options.extend(asked);
        match (what, session) {
            ("Start", Some(session)) => portal.call_method(what, &(session, "", options)),
            ("RequestBackground", _) => portal.call_method(what, &("", options)),
            (_, Some(session)) => portal.call_method(what, &(session, options)),
            (_, None) => portal.call_method(what, &(options,)),
        }
    })
}

/// Has `ask` ask the portal for something, with these options among its own, and waits until the
/// user has answered.
fn answered<'a>(
    connection: &Connection,
    what: &str,
    ask: impl FnOnce(Options<'a>) -> zbus::Result<Message>,
) -> Result<Option<Answers>> {
    let token = token();
    let name = connection
        .unique_name()
        .context("the desktop has no name for koeyo")?;
    let name = name.trim_start_matches(':').replace('.', "_");
    // It may be answered before the portal says where, but that's known.
    let path = format!("{PATH}/request/{name}/{token}");
    let answers = Proxy::new(connection, NAME, ObjectPath::try_from(path)?, REQUEST)?;
    let mut answers = answers.receive_signal("Response")?;
    ask(Options::from([("handle_token", Value::from(token))]))
        .with_context(|| format!("asking the desktop ({what})"))?;
    let answer = answers.next().context("the desktop didn't answer")?;
    match answer.body().deserialize::<(u32, Answers)>()? {
        (0, answers) => Ok(Some(answers)),
        (1, _) => Ok(None),
        (code, _) => bail!("the desktop couldn't do it ({what}: {code})"),
    }
}

/// Whether a session was closed, as soon as that's told.
fn closes(connection: &Connection, session: &OwnedObjectPath) -> Result<Arc<AtomicBool>> {
    let closed = Arc::<AtomicBool>::default();
    let session = Proxy::new(connection, NAME, session.clone(), SESSION)?;
    let mut told = session.receive_signal("Closed")?;
    let tell = closed.clone();
    // It ends with the connection.
    thread::Builder::new()
        .name("shared session".into())
        .spawn(move || {
            told.next();
            tell.store(true, Ordering::Relaxed);
        })?;
    Ok(closed)
}
