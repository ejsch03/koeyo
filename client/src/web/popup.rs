//! What shows in a corner of the screen when a message names the user while they look at something
//! else: a notification, which the browser shows as the system does others. The user has to allow
//! that first.
//!
//! Phones only show those of a service worker, so that's who shows them (`service.js`, which does
//! nothing else): it also hears that one is clicked, brings the page to the front, and tells it.

use super::web::page;
use js_sys::{Array, Object, Promise, Reflect};
use koeyo_common::proto::{ChannelId, MessageId};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    MessageEvent, Notification, NotificationOptions, NotificationPermission,
    ServiceWorkerRegistration,
};

/// What shows them.
const SERVICE: &str = "service.js";

#[wasm_bindgen]
extern "C" {
    type Service;

    #[wasm_bindgen(method, catch, js_name = getNotifications)]
    fn get_notifications(this: &Service, which: &Object) -> Result<Promise, JsValue>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Popup {
    pub channel: ChannelId,
    /// The newest one that it tells of.
    pub message: MessageId,
    pub title: String,
    pub text: String,
}

/// All that show: one for each channel, with what came last.
pub struct Popups {
    /// The newest message that each channel's tells of.
    shown: Rc<RefCell<HashMap<ChannelId, MessageId>>>,
}

/// Whether this browser has them at all.
fn is_possible() -> bool {
    page::has(&page::window(), "Notification")
        && page::has(&page::window().navigator(), "serviceWorker")
}

/// Whether the user lets them show.
pub fn is_allowed() -> bool {
    is_possible() && Notification::permission() == NotificationPermission::Granted
}

/// Has the browser ask the user for that, unless they've said what they want. Then says why there
/// won't be any, if so.
pub fn ask(then: impl FnOnce(Option<String>) + 'static) {
    if !is_possible() {
        let why = match page::is_apple() && page::is_touched() {
            true => "Put koeyo on your home screen first: pages can't show pop-ups here.",
            false => "This browser has no pop-ups.",
        };
        return then(Some(why.into()));
    }
    let asked = Notification::request_permission();
    spawn_local(async move {
        if let Ok(asked) = asked {
            let _ = JsFuture::from(asked).await;
        }
        let why = "Your browser doesn't let koeyo show pop-ups: see its settings for this page.";
        then((!is_allowed()).then(|| why.into()));
    });
}

impl Popups {
    /// `open` hears of the channel that the user clicks.
    pub fn new(open: impl Fn(ChannelId) + 'static) -> Self {
        if is_possible() {
            let service = page::window().navigator().service_worker();
            page::hear(&service, "message", move |event: MessageEvent| {
                if let Some(channel) = event.data().as_f64() {
                    open(ChannelId(channel as i64));
                }
            });
        }
        Self {
            shown: Rc::default(),
        }
    }

    pub fn show(&self, popup: Popup) {
        if !is_allowed() {
            return;
        }
        self.shown.borrow_mut().insert(popup.channel, popup.message);
        spawn_local(async move {
            if let Err(e) = show(&popup).await {
                tracing::warn!("no pop-up shows: {}", page::said(&e));
            }
        });
    }

    /// Shows one for the user to see how that is, and says why not, if there's none.
    pub fn attempt(&self, popup: Popup, tried: impl FnOnce(Option<String>) + 'static) {
        ask(move |trouble| {
            if trouble.is_some() {
                return tried(trouble);
            }
            spawn_local(async move {
                let shown = show(&popup).await;
                tried(
                    shown
                        .err()
                        .map(|e| format!("That didn't work: {}.", page::said(&e))),
                );
            });
        });
    }

    /// The user has seen what's in a channel, up to a message.
    pub fn seen(&self, channel: ChannelId, message: MessageId) {
        self.remove(|at, shown| at == channel && shown <= message);
    }

    /// A message isn't there anymore.
    pub fn deleted(&self, message: MessageId) {
        self.remove(|_, shown| shown == message);
    }

    /// Takes all of them away.
    pub fn clear(&self) {
        self.remove(|_, _| true);
    }

    fn remove(&self, gone: impl Fn(ChannelId, MessageId) -> bool) {
        let mut shown = self.shown.borrow_mut();
        let gone = shown.extract_if(|channel, message| gone(*channel, *message));
        for channel in gone.map(|(channel, _)| channel).collect::<Vec<_>>() {
            spawn_local(async move {
                let _ = remove(channel).await;
            });
        }
    }
}

/// What shows them, once it's there.
async fn service() -> Result<ServiceWorkerRegistration, JsValue> {
    let services = page::window().navigator().service_worker();
    // (That's the same one if there's one already.)
    JsFuture::from(services.register(SERVICE)).await?;
    Ok(JsFuture::from(services.ready()?).await?.unchecked_into())
}

fn tag(channel: ChannelId) -> String {
    format!("koeyo-{}", channel.0)
}

/// Shows it, in place of the one for the same channel.
async fn show(popup: &Popup) -> Result<(), JsValue> {
    let about = NotificationOptions::new();
    about.set_body(&popup.text);
    about.set_icon("icon-192.png");
    about.set_tag(&tag(popup.channel));
    about.set_data(&(popup.channel.0 as f64).into());
    // (koeyo has a sound of its own for that.)
    about.set_silent(Some(true));
    let shown = service().await?;
    JsFuture::from(shown.show_notification_with_options(&popup.title, &about)?).await?;
    Ok(())
}

async fn remove(channel: ChannelId) -> Result<(), JsValue> {
    let which = Object::new();
    Reflect::set(&which, &"tag".into(), &tag(channel).into())?;
    let service = service().await?;
    let shown = service
        .unchecked_ref::<Service>()
        .get_notifications(&which)?;
    let shown: Array = JsFuture::from(shown).await?.unchecked_into();
    for notification in shown.iter() {
        notification.unchecked_into::<Notification>().close();
    }
    Ok(())
}
