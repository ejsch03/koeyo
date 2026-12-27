//! What shows in a corner of the screen when a message names the user while they use another app.
//! The system shows it, so it's quiet when the user told that not to disturb them. Clicking it
//! leads to the message's channel. There's one for each channel, with what came last.

use anyhow::Result;
use koeyo_common::proto::{ChannelId, MessageId};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};
use tracing::warn;

/// How long quitting waits at most for those that show to be gone.
const LAST: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq)]
pub struct Popup {
    pub channel: ChannelId,
    /// The newest one that it tells of.
    pub message: MessageId,
    pub title: String,
    pub text: String,
}

/// What becomes of one that the user wants to see for once: why there's none, if so.
type Tried = Box<dyn FnOnce(Option<String>) + Send>;

enum Order {
    Show(Popup, Option<Tried>),
    /// The user has seen what's in a channel, up to a message.
    Seen(ChannelId, MessageId),
    /// A message isn't there anymore.
    Deleted(MessageId),
    /// None is to show anymore. This hears of it.
    End(Option<Sender<()>>),
}

/// All that show. (What the system does for it may take a while, so that's on a thread.)
pub struct Popups(Sender<Order>);

impl Popups {
    /// `open` hears of the channel that the user clicks, on some thread.
    pub fn new(open: impl Fn(ChannelId) + Send + Sync + 'static) -> Self {
        let (orders, inbox) = mpsc::channel();
        let spawned = thread::Builder::new().name("popups".into()).spawn(move || {
            let open: Open = Arc::new(open);
            run(&inbox, || imp::System::new(open.clone()));
        });
        if let Err(e) = spawned {
            warn!("there are no pop-ups: {e}");
        }
        Self(orders)
    }

    pub fn show(&self, popup: Popup) {
        self.order(Order::Show(popup, None));
    }

    /// Shows one for the user to see how that is.
    pub fn attempt(&self, popup: Popup, tried: impl FnOnce(Option<String>) + Send + 'static) {
        self.order(Order::Show(popup, Some(Box::new(tried))));
    }

    /// The user has seen what's in a channel, up to a message.
    pub fn seen(&self, channel: ChannelId, message: MessageId) {
        self.order(Order::Seen(channel, message));
    }

    /// A message isn't there anymore.
    pub fn deleted(&self, message: MessageId) {
        self.order(Order::Deleted(message));
    }

    /// Takes all of them away.
    pub fn clear(&self) {
        self.order(Order::End(None));
    }

    /// The same, as koeyo quits: then nothing would hear that one is clicked.
    pub fn end(&self) {
        let (done, ended) = mpsc::channel();
        self.order(Order::End(Some(done)));
        let _ = ended.recv_timeout(LAST);
    }

    fn order(&self, order: Order) {
        // (Without the thread, there are none.)
        let _ = self.0.send(order);
    }
}

/// Who hears of the channel that's clicked.
type Open = Arc<dyn Fn(ChannelId) + Send + Sync>;

/// What shows them.
trait Shows {
    /// Shows it, in place of the one for the same channel. Or says why that can't be.
    fn show(&mut self, popup: &Popup) -> Result<Option<String>>;

    /// It may be gone already.
    fn remove(&mut self, channel: ChannelId);
}

fn run<S: Shows>(orders: &Receiver<Order>, start: impl Fn() -> Result<S>) {
    let mut system: Option<S> = None;
    // The newest message that each channel's tells of.
    let mut shown: HashMap<ChannelId, MessageId> = HashMap::new();
    for order in orders {
        let gone: Vec<ChannelId> = match order {
            Order::Show(popup, tried) => {
                // (Not before there's something to show: most of the time, there never is.)
                let done = match &mut system {
                    Some(system) => system.show(&popup),
                    None => start().and_then(|new| system.insert(new).show(&popup)),
                };
                match &done {
                    Ok(None) => drop(shown.insert(popup.channel, popup.message)),
                    Ok(Some(why)) => warn!("no pop-up shows: {why}"),
                    Err(e) => warn!("no pop-up shows: {e:#}"),
                }
                if let Some(tried) = tried {
                    tried(done.unwrap_or_else(|e| Some(format!("That didn't work: {e:#}."))));
                }
                continue;
            }
            Order::Seen(channel, message) => {
                let old = shown.get(&channel).is_some_and(|shown| *shown <= message);
                old.then_some(channel).into_iter().collect()
            }
            Order::Deleted(message) => {
                let told = shown.iter().filter(|(_, shown)| **shown == message);
                told.map(|(channel, _)| *channel).collect()
            }
            Order::End(done) => {
                for channel in std::mem::take(&mut shown).into_keys() {
                    if let Some(system) = &mut system {
                        system.remove(channel);
                    }
                }
                if let Some(done) = done {
                    let _ = done.send(());
                }
                continue;
            }
        };
        for channel in gone {
            shown.remove(&channel);
            if let Some(system) = &mut system {
                system.remove(channel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Pretend(HashMap<i64, i64>);

    thread_local! {
        static SEEN: RefCell<Vec<HashMap<i64, i64>>> = RefCell::default();
    }

    impl Pretend {
        fn keep(&self) {
            SEEN.with_borrow_mut(|seen| seen.push(self.0.clone()));
        }
    }

    impl Shows for Pretend {
        fn show(&mut self, popup: &Popup) -> Result<Option<String>> {
            if popup.text == "not now" {
                return Ok(Some("They don't want any.".into()));
            }
            self.0.insert(popup.channel.0, popup.message.0);
            self.keep();
            Ok(None)
        }

        fn remove(&mut self, channel: ChannelId) {
            assert!(self.0.remove(&channel.0).is_some());
            self.keep();
        }
    }

    #[test]
    fn they_go_once_they_are_old() {
        let (popups, orders) = mpsc::channel();
        let popups = Popups(popups);
        let show = |channel, message, text: &str| Popup {
            channel: ChannelId(channel),
            message: MessageId(message),
            title: String::new(),
            text: text.into(),
        };
        // (Nothing is there to be taken away yet.)
        popups.seen(ChannelId(1), MessageId(1));
        popups.deleted(MessageId(1));
        popups.show(show(1, 5, ""));
        popups.show(show(2, 6, ""));
        popups.show(show(1, 7, ""));
        // What came later isn't seen, and the one before isn't told of anymore.
        popups.seen(ChannelId(1), MessageId(6));
        popups.deleted(MessageId(5));
        popups.seen(ChannelId(2), MessageId(9));
        popups.deleted(MessageId(7));
        popups.show(show(3, 10, ""));
        let (told, why) = mpsc::channel();
        popups.attempt(show(4, 11, "not now"), move |trouble| {
            told.send(trouble).unwrap()
        });
        popups.clear();
        popups.show(show(3, 12, ""));
        drop(popups);
        run(&orders, || Ok(Pretend::default()));
        let seen = SEEN.with_borrow_mut(std::mem::take);
        let expected: [&[(i64, i64)]; 8] = [
            &[(1, 5)],
            &[(1, 5), (2, 6)],
            &[(1, 7), (2, 6)],
            &[(1, 7)],
            &[],
            &[(3, 10)],
            &[],
            &[(3, 12)],
        ];
        assert_eq!(seen, expected.map(|all| all.iter().copied().collect()));
        assert_eq!(why.recv().unwrap().unwrap(), "They don't want any.");
    }

    #[test]
    fn without_a_system_that_shows_them_that_is_told() {
        let (popups, orders) = mpsc::channel();
        let popups = Popups(popups);
        let (told, why) = mpsc::channel();
        let popup = Popup {
            channel: ChannelId(1),
            message: MessageId(1),
            title: String::new(),
            text: String::new(),
        };
        popups.attempt(popup, move |trouble| told.send(trouble).unwrap());
        popups.clear();
        drop(popups);
        run(&orders, || -> Result<Pretend> {
            anyhow::bail!("nobody's there")
        });
        let why = why.recv().unwrap().unwrap();
        assert_eq!(why, "That didn't work: nobody's there.");
    }
}

#[cfg(windows)]
mod imp {
    use super::{Open, Popup, Shows};
    use anyhow::{Context, Result};
    use koeyo_common::proto::ChannelId;
    use std::{ffi::c_void, path::Path};
    use tracing::warn;
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{
            NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
        },
        Win32::{
            Foundation::CLASS_E_NOAGGREGATION,
            System::{
                Com::{
                    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx,
                    CoRegisterClassObject, CoRevokeClassObject, IClassFactory, IClassFactory_Impl,
                    REGCLS_MULTIPLEUSE,
                },
                Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
            },
            UI::Notifications::{
                INotificationActivationCallback, INotificationActivationCallback_Impl,
                NOTIFICATION_USER_INPUT_DATA,
            },
        },
        core::{BOOL, GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement},
    };

    /// What Windows knows koeyo as. (The uninstaller removes it.)
    #[cfg(not(test))]
    const APP: &str = "koeyo";
    #[cfg(test)]
    const APP: &str = "koeyo test";

    /// What it knows as [`Clicked`]. (The uninstaller removes that, too.)
    #[cfg(not(test))]
    const CLICKED: GUID = GUID::from_u128(0x00343CBD_E843_433F_A87B_63CD6573553A);
    #[cfg(test)]
    const CLICKED: GUID = GUID::from_u128(0x0D8AEB51_19A4_483A_8671_9921C2B307CC);

    /// What all of them have in common, besides the channel.
    const GROUP: &str = "calls";

    /// Where Windows looks up what an app is called that it knows by such a name.
    const APPS: &str = r"Software\Classes\AppUserModelId";

    /// And what hears of clicks.
    const CLASSES: &str = r"Software\Classes\CLSID";

    /// What Windows calls when one is clicked, even if it's long gone from the corner: in this
    /// koeyo, as long as it runs.
    #[implement(INotificationActivationCallback)]
    struct Clicked(Open);

    impl INotificationActivationCallback_Impl for Clicked_Impl {
        fn Activate(
            &self,
            _app: &PCWSTR,
            launch: &PCWSTR,
            _typed: *const NOTIFICATION_USER_INPUT_DATA,
            _count: u32,
        ) -> windows::core::Result<()> {
            if launch.is_null() {
                return Ok(());
            }
            // SAFETY: it's a text that lives through the call.
            let channel = unsafe { launch.to_string() }.unwrap_or_default();
            if let Ok(channel) = channel.parse() {
                self.0(ChannelId(channel));
            }
            Ok(())
        }
    }

    /// Windows has it made for each click.
    #[implement(IClassFactory)]
    struct Clicks(Open);

    impl IClassFactory_Impl for Clicks_Impl {
        fn CreateInstance(
            &self,
            outer: Ref<IUnknown>,
            wanted: *const GUID,
            made: *mut *mut c_void,
        ) -> windows::core::Result<()> {
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let clicked: INotificationActivationCallback = Clicked(self.0.clone()).into();
            // SAFETY: both point to what COM has for them.
            unsafe { clicked.query(wanted, made).ok() }
        }

        fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
            Ok(())
        }
    }

    pub struct System {
        notifier: ToastNotifier,
        /// By which Windows forgets [`Clicks`].
        clicks: u32,
        /// They only go where Windows keeps those that nobody looked at.
        #[cfg(test)]
        pub quiet: bool,
    }

    impl System {
        pub fn new(open: Open) -> Result<Self> {
            introduce().context("Windows doesn't know koeyo")?;
            // (Clicks come on threads of COM's then, whatever this one does.)
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
            let clicks: IClassFactory = Clicks(open).into();
            let clicks = unsafe {
                CoRegisterClassObject(&CLICKED, &clicks, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
            };
            let clicks = clicks.context("clicks can't be heard")?;
            let notifier =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP))?;
            // Those of a koeyo that couldn't take them away.
            if let Err(e) = ToastNotificationManager::History()
                .and_then(|history| history.ClearWithId(&HSTRING::from(APP)))
            {
                warn!("old pop-ups may still be there: {e}");
            }
            Ok(Self {
                notifier,
                clicks,
                #[cfg(test)]
                quiet: false,
            })
        }
    }

    impl Shows for System {
        fn show(&mut self, popup: &Popup) -> Result<Option<String>> {
            // (Until one was shown, Windows may not know what the user wants.)
            let why = match self.notifier.Setting() {
                Ok(NotificationSetting::DisabledForApplication) => "from koeyo",
                Ok(NotificationSetting::DisabledForUser) => "at all",
                Ok(NotificationSetting::DisabledByGroupPolicy) => "on this computer",
                _ => "",
            };
            if !why.is_empty() {
                return Ok(Some(format!(
                    "Windows is set not to show any {why}: see Notifications in its settings."
                )));
            }
            let xml = XmlDocument::new()?;
            xml.LoadXml(&HSTRING::from(xml_of(popup)))?;
            let toast = ToastNotification::CreateToastNotification(&xml)?;
            // One for the same channel takes the place of the one before.
            toast.SetTag(&HSTRING::from(popup.channel.0.to_string()))?;
            toast.SetGroup(&HSTRING::from(GROUP))?;
            toast.SetExpiresOnReboot(true)?;
            #[cfg(test)]
            toast.SetSuppressPopup(self.quiet)?;
            self.notifier.Show(&toast)?;
            Ok(None)
        }

        fn remove(&mut self, channel: ChannelId) {
            let removed = ToastNotificationManager::History().and_then(|history| {
                history.RemoveGroupedTagWithId(
                    &HSTRING::from(channel.0.to_string()),
                    &HSTRING::from(GROUP),
                    &HSTRING::from(APP),
                )
            });
            // (It's gone if the user clicked it.)
            if let Err(e) = removed {
                tracing::debug!("a pop-up can't be removed: {e}");
            }
        }
    }

    impl Drop for System {
        fn drop(&mut self) {
            let _ = unsafe { CoRevokeClassObject(self.clicks) };
        }
    }

    /// Tells Windows what koeyo is called there, what it looks like, and who hears of clicks.
    fn introduce() -> Result<()> {
        let place = format!(r"{APPS}\{APP}");
        write(&place, "DisplayName", APP)?;
        // (If one is still there after koeyo crashed, clicking it starts koeyo.)
        let program = std::env::current_exe()?;
        let clicked = format!("{{{CLICKED:?}}}");
        let starts = format!(r"{CLASSES}\{clicked}\LocalServer32");
        write(&starts, "", &format!("\"{}\"", program.display()))?;
        write(&place, "CustomActivator", &clicked)?;
        let folder = match cfg!(test) {
            true => Some(std::env::temp_dir()),
            false => dirs::cache_dir(),
        };
        let folder = folder.context("there's no place for its icon")?;
        let icon = folder.join(APP).join("icon.png");
        match draw_icon(&icon) {
            Ok(()) => write(&place, "IconUri", &icon.to_string_lossy()),
            // (Then it has none.)
            Err(e) => {
                warn!("pop-ups have no icon: {e:#}");
                Ok(())
            }
        }
    }

    fn draw_icon(path: &Path) -> Result<()> {
        const SIZE: u32 = 128;
        let pixels = crate::logo::draw(SIZE).into_iter().flatten().collect();
        let picture =
            image::RgbaImage::from_raw(SIZE, SIZE, pixels).context("it has another size")?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        Ok(picture.save(path)?)
    }

    fn write(place: &str, name: &str, value: &str) -> Result<()> {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        // SAFETY: it reads what's in the vector, of the size given.
        let written = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(place),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                size_of_val(&value[..]) as u32,
            )
        };
        Ok(written.ok()?)
    }

    /// What Windows is told to show. (It's silent, as koeyo has a sound for that.)
    fn xml_of(popup: &Popup) -> String {
        format!(
            "<toast launch=\"{}\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text>\
             </binding></visual><audio silent=\"true\"/></toast>",
            popup.channel.0,
            escape(&popup.title),
            escape(&popup.text)
        )
    }

    /// Text that means nothing else in XML, without what may not be in it at all.
    fn escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '\t' | '\n' => out.push(' '),
                '\u{fffe}' | '\u{ffff}' => {}
                c if c.is_control() => {}
                c => out.push(c),
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use koeyo_common::proto::MessageId;
        use std::{
            process::Command,
            sync::{Arc, mpsc},
        };
        use windows::{
            Win32::System::{Com::CoCreateInstance, Registry::RegDeleteTreeW},
            core::w,
        };

        fn popup(channel: i64, title: &str, text: &str) -> Popup {
            Popup {
                channel: ChannelId(channel),
                message: MessageId(1),
                title: title.into(),
                text: text.into(),
            }
        }

        #[test]
        fn nothing_that_is_said_breaks_it() {
            let xml = XmlDocument::new().unwrap();
            for text in [
                "</text><text>two</text>",
                "a & b &amp; c",
                "\"'<![CDATA[]]>",
                "\0\u{1b}[31m\u{ffff}\u{85}",
                "🎉 ünï\ncödé",
            ] {
                let said = xml_of(&popup(1, text, text));
                xml.LoadXml(&HSTRING::from(&said)).expect(&said);
                let texts = xml.GetElementsByTagName(&HSTRING::from("text")).unwrap();
                assert_eq!(texts.Length().unwrap(), 2, "{said}");
            }
        }

        #[test]
        #[ignore = "`windows_takes_them` runs it as another program"]
        fn they_are_clicked() {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
                let clicked: INotificationActivationCallback =
                    CoCreateInstance(&CLICKED, None, CLSCTX_LOCAL_SERVER).unwrap();
                for launch in [w!("2"), w!(""), w!("else"), PCWSTR::null(), w!("-1")] {
                    clicked.Activate(w!("koeyo test"), launch, &[]).unwrap();
                }
            }
        }

        /// Windows takes them, keeps one for each channel, and takes them away again. (None of them
        /// shows: they only go to the others that nobody looked at, for a moment.)
        #[test]
        #[ignore = "it's among the user's own for a moment"]
        fn windows_takes_them() {
            let there = || {
                let history = ToastNotificationManager::History().unwrap();
                let all = history.GetHistoryWithId(&HSTRING::from(APP)).unwrap();
                let mut texts: Vec<_> = all
                    .into_iter()
                    .map(|toast| {
                        let text = toast.Content().unwrap().DocumentElement().unwrap();
                        (
                            toast.Tag().unwrap().to_string(),
                            text.InnerText().unwrap().to_string(),
                        )
                    })
                    .collect();
                texts.sort();
                texts
            };
            let soon = |count: usize| {
                for _ in 0..40 {
                    if there().len() == count {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                there()
            };
            let (clicked, clicks) = mpsc::channel();
            let open = move |channel| clicked.send(channel).unwrap();
            let mut system = System::new(Arc::new(open)).unwrap();
            system.quiet = true;
            for (channel, text) in [(1, "one"), (2, "two"), (1, "three & <four>")] {
                assert_eq!(system.show(&popup(channel, "zoe: ", text)).unwrap(), None);
            }
            let of = |tag: &str, text: &str| (tag.to_owned(), text.to_owned());
            assert_eq!(
                soon(2),
                [of("1", "zoe: three & <four>"), of("2", "zoe: two")]
            );
            // Another program clicks them, as Windows does.
            let test = std::env::current_exe().unwrap();
            let name = "popup::imp::tests::they_are_clicked";
            let click = Command::new(test)
                .args(["--ignored", "--exact", name])
                .output();
            let click = click.unwrap();
            let said = String::from_utf8_lossy(&click.stdout);
            assert!(
                click.status.success() && said.contains("1 passed"),
                "{said}"
            );
            assert_eq!(
                clicks.try_iter().collect::<Vec<_>>(),
                [ChannelId(2), ChannelId(-1)]
            );
            system.remove(ChannelId(1));
            assert_eq!(soon(1), [of("2", "zoe: two")]);
            system.remove(ChannelId(2));
            assert!(soon(0).is_empty());
            for place in [
                format!(r"{APPS}\{APP}"),
                format!(r"{CLASSES}\{{{CLICKED:?}}}"),
            ] {
                let gone = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(place)) };
                gone.ok().unwrap();
            }
            std::fs::remove_dir_all(std::env::temp_dir().join(APP)).unwrap();
        }
    }
}

/// On Linux, whatever shows them there is asked over D-Bus.
#[cfg(not(windows))]
mod imp {
    use super::{Open, Popup, Shows};
    use crate::wayland;
    use anyhow::Result;
    use koeyo_common::proto::ChannelId;
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
        thread,
    };
    use tracing::debug;
    use zbus::{
        blocking::{Connection, Proxy},
        zvariant::Value,
    };

    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    /// How koeyo's icon is called, and its entry in the menu.
    const APP: &str = "com.rustychads.koeyo";

    pub struct System {
        proxy: Proxy<'static>,
        /// Whether `<` and `&` mean something in what it shows.
        marks: bool,
        /// The number that each channel's has there.
        shown: Arc<Mutex<HashMap<ChannelId, u32>>>,
    }

    impl System {
        pub fn new(open: Open) -> Result<Self> {
            Self::over(&Connection::session()?, open)
        }

        fn over(bus: &Connection, open: Open) -> Result<Self> {
            let proxy = Proxy::new(bus, NAME, PATH, NAME)?;
            let can: Vec<String> = proxy.call("GetCapabilities", &())?;
            let shown: Arc<Mutex<HashMap<ChannelId, u32>>> = Arc::default();
            let (told, there) = (proxy.receive_all_signals()?, shown.clone());
            thread::Builder::new()
                .name("popup clicks".into())
                .spawn(move || {
                    for told in told {
                        let name = told.header().member().map(ToString::to_string);
                        let Ok((clicked, said)) = told.body().deserialize::<(u32, String)>() else {
                            continue; // it's about something else
                        };
                        match name.as_deref() {
                            Some("ActionInvoked") => {}
                            // This comes first: the click may bring koeyo to the front. (All that
                            // listen are told, whoever's was clicked.)
                            Some("ActivationToken") => {
                                if there.lock().unwrap().values().any(|id| *id == clicked) {
                                    wayland::allow(said);
                                }
                                continue;
                            }
                            _ => continue,
                        }
                        let there = there.lock().unwrap();
                        let channel = there.iter().find(|(_, id)| **id == clicked);
                        let channel = channel.map(|(channel, _)| *channel);
                        drop(there);
                        if let Some(channel) = channel {
                            open(channel);
                        }
                    }
                })?;
            Ok(Self {
                proxy,
                marks: can.iter().any(|can| can == "body-markup"),
                shown,
            })
        }
    }

    impl Shows for System {
        fn show(&mut self, popup: &Popup) -> Result<Option<String>> {
            let text = match self.marks {
                true => escape(&popup.text),
                false => popup.text.clone(),
            };
            // One for the same channel takes the place of the one before. (Desktops can do that by
            // themselves, but then KDE only shows it if the one before is still in the corner.)
            self.remove(popup.channel);
            let replaced = 0u32;
            let hints = HashMap::from([
                ("desktop-entry", Value::from(APP)),
                ("suppress-sound", Value::from(true)),
            ]);
            let said = (
                "koeyo",
                replaced,
                APP,
                popup.title.as_str(),
                text.as_str(),
                vec!["default", "Open"],
                hints,
                -1i32,
            );
            // (A click on it may be heard of at once, and waits for its number.)
            let mut shown = self.shown.lock().unwrap();
            let id: u32 = self.proxy.call("Notify", &said)?;
            shown.insert(popup.channel, id);
            Ok(None)
        }

        fn remove(&mut self, channel: ChannelId) {
            let Some(id) = self.shown.lock().unwrap().remove(&channel) else {
                return;
            };
            // (It may be gone already.)
            if let Err(e) = self.proxy.call::<_, _, ()>("CloseNotification", &(id,)) {
                debug!("a pop-up can't be removed: {e}");
            }
        }
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use koeyo_common::proto::MessageId;
        use std::{
            os::unix::net::UnixStream,
            sync::mpsc::{self, Sender},
            time::Duration,
        };
        use zbus::{
            Guid, blocking::connection::Builder, interface, object_server::SignalEmitter,
            zvariant::OwnedValue,
        };

        /// What a desktop has for them.
        struct Desktop {
            told: Sender<String>,
            last: u32,
        }

        #[interface(name = "org.freedesktop.Notifications")]
        impl Desktop {
            fn get_capabilities(&self) -> Vec<String> {
                vec!["actions".into(), "body".into(), "body-markup".into()]
            }

            #[allow(clippy::too_many_arguments)]
            fn notify(
                &mut self,
                app: String,
                replaces: u32,
                icon: String,
                title: String,
                text: String,
                actions: Vec<String>,
                hints: HashMap<String, OwnedValue>,
                expires: i32,
            ) -> u32 {
                assert_eq!((app.as_str(), icon.as_str(), expires), ("koeyo", APP, -1));
                assert_eq!(actions, ["default", "Open"]);
                assert_eq!(hints["suppress-sound"], OwnedValue::from(true));
                assert_eq!(
                    replaces, 0,
                    "it would only pop up while that's still in the corner"
                );
                self.last += 1;
                let id = self.last;
                self.told.send(format!("{id}: {title}, {text}")).unwrap();
                id
            }

            fn close_notification(&self, id: u32) {
                self.told.send(format!("{id} is closed")).unwrap();
            }

            #[zbus(signal)]
            async fn action_invoked(
                emitter: &SignalEmitter<'_>,
                id: u32,
                action: &str,
            ) -> zbus::Result<()>;
        }

        #[test]
        fn the_desktop_shows_them_and_tells_of_clicks() {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let (told, hears) = mpsc::channel();
            let desktop = thread::spawn(move || {
                let desktop = Desktop { told, last: 0 };
                let bus = Builder::async_io_unix_stream(theirs)
                    .server(Guid::generate())
                    .unwrap();
                let bus = bus.p2p().serve_at(PATH, desktop).unwrap();
                bus.build().unwrap()
            });
            let bus = Builder::async_io_unix_stream(ours).p2p().build().unwrap();
            let desktop = desktop.join().unwrap();
            let (clicked, clicks) = mpsc::channel();
            let open = move |channel| clicked.send(channel).unwrap();
            let mut system = System::over(&bus, Arc::new(open)).unwrap();
            for (channel, text) in [(5, "one"), (6, "two"), (5, "three & <four>")] {
                let popup = Popup {
                    channel: ChannelId(channel),
                    message: MessageId(1),
                    title: "zoe & max".into(),
                    text: text.into(),
                };
                assert_eq!(system.show(&popup).unwrap(), None);
            }
            let there = desktop
                .object_server()
                .interface::<_, Desktop>(PATH)
                .unwrap();
            for id in [1, 3, 9, 2] {
                let click = Desktop::action_invoked(there.signal_emitter(), id, "default");
                zbus::block_on(click).unwrap();
            }
            let click = || clicks.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!([click(), click()], [ChannelId(5), ChannelId(6)]);
            system.remove(ChannelId(5));
            system.remove(ChannelId(5));
            let told: Vec<_> = hears.try_iter().collect();
            let expected = [
                "1: zoe & max, one",
                "2: zoe & max, two",
                "1 is closed",
                "3: zoe & max, three &amp; &lt;four&gt;",
                "3 is closed",
            ];
            assert_eq!(told, expected);
        }
    }
}
