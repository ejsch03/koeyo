//! What winit leaves out on Wayland: files and pictures that are dragged into the window
//! (`app/drops.rs` says what's in them), the colors of its title bar, and coming to the front.
//!
//! No app comes to the front there by itself. The desktop hands out a token when the user does
//! something that's meant to lead to an app, such as clicking what popped up, and only takes that
//! one from it.

use crate::{
    AppWindow,
    app::drops::offered::{self, Dragged, Offer},
    stage,
};
use anyhow::{Context as _, Result};
use koeyo_screen::{signal::Signal, surface::Parent, wayland as screen};
use std::{
    cell::RefCell,
    ffi::c_void,
    io::PipeReader,
    os::fd::AsFd,
    ptr::NonNull,
    sync::{Arc, Mutex, PoisonError},
};
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
    },
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::XdgActivationTokenV1, xdg_activation_v1::XdgActivationV1,
};

use wayland_protocols_plasma::server_decoration_palette::client::{
    org_kde_kwin_server_decoration_palette::OrgKdeKwinServerDecorationPalette as Bar,
    org_kde_kwin_server_decoration_palette_manager::OrgKdeKwinServerDecorationPaletteManager as Bars,
};

thread_local! {
    /// There once the window was, until koeyo quits.
    static DESKTOP: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

/// What lets koeyo come to the front, once.
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

struct Desktop {
    connection: Connection,
    handle: QueueHandle<Drags>,
    activation: Option<XdgActivationV1>,
    /// What gives title bars their colors, on KDE, and does for the window's.
    bars: Option<Bars>,
    bar: Option<Bar>,
    _drags: Option<screen::Listening>,
}

/// Starts it, once there's a window, if that's one of Wayland's. (On the window's thread, as the
/// rest here.)
pub fn start(window: &AppWindow) {
    let desktop = match stage::parent(window) {
        Ok(Parent::Wayland(display, _)) => {
            // SAFETY: it's there for as long as the window's thread runs its loop, and all this
            // ends right after (see `end`).
            Desktop::new(unsafe { screen::connection(display) })
        }
        _ => return,
    };
    match desktop {
        Ok(desktop) => DESKTOP.set(Some(desktop)),
        Err(e) => warn!("nothing can be dragged into the window: {e:#}"),
    }
}

/// The connection to the desktop is about to end.
pub fn end() {
    DESKTOP.take();
}

/// The desktop lets koeyo come to the front with this, as the user did something that leads there.
pub fn allow(token: String) {
    *TOKEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(token);
}

/// What another program that started koeyo passed on for that.
pub fn passed_on() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|token| !token.is_empty())
}

/// Brings the window to the front, if there's something that lets koeyo do that.
pub fn bring_up(window: &AppWindow) {
    let token = TOKEN.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(token) = token else { return };
    let Ok(Parent::Wayland(_, surface)) = stage::parent(window) else {
        return;
    };
    DESKTOP.with_borrow(|desktop| {
        let Some(Desktop {
            connection,
            activation: Some(activation),
            ..
        }) = desktop
        else {
            return;
        };
        // SAFETY: it's the window's, which is there while this runs.
        match unsafe { screen::window(connection, surface) } {
            Ok(surface) => {
                activation.activate(token, &surface);
                let _ = connection.flush();
            }
            Err(e) => warn!("the window may be behind others: {e:#}"),
        }
    });
}

/// The bar at the top of this window has the colors in that file, if KDE draws it. (It's to be the
/// app's window. Each time that's made anew, it takes this again.)
pub fn color_bar(window: NonNull<c_void>, file: &str) -> Result<()> {
    DESKTOP.with_borrow_mut(|desktop| {
        let Some(desktop) = desktop else {
            return Ok(());
        };
        let Some(bars) = &desktop.bars else {
            return Ok(());
        };
        // SAFETY: it's the window's, which is there while this runs.
        let window = unsafe { screen::window(&desktop.connection, window) }?;
        let bar = bars.create(&window, &desktop.handle, ());
        bar.set_palette(file.into());
        // (Now that there's another. Without any, it would have the desktop's colors meanwhile.)
        if let Some(last) = desktop.bar.replace(bar) {
            last.release();
        }
        desktop.connection.flush()?;
        Ok(())
    })
}

impl Desktop {
    fn new(connection: Connection) -> Result<Self> {
        let (globals, queue) = registry_queue_init::<Drags>(&connection)?;
        let handle = queue.handle();
        let activation = globals.bind(&handle, 1..=1, ()).ok();
        let bars = globals.bind(&handle, 1..=1, ()).ok();
        let devices = globals.bind::<WlDataDeviceManager, _, _>(&handle, 3..=3, ());
        let drags = devices
            .context("this desktop has none")
            .and_then(|devices| {
                let seat: WlSeat = globals.bind(&handle, 1..=1, ())?;
                let device = devices.get_data_device(&seat, &handle, ());
                listen(connection.clone(), queue, device)
            })
            .inspect_err(|e| warn!("nothing can be dragged into the window: {e:#}"));
        Ok(Self {
            connection,
            handle,
            activation,
            bars,
            bar: None,
            _drags: drags.ok(),
        })
    }
}

fn listen(
    connection: Connection,
    queue: EventQueue<Drags>,
    device: WlDataDevice,
) -> Result<screen::Listening> {
    let drags = Drags {
        _device: device,
        offered: Vec::new(),
        over: None,
    };
    screen::Listening::start("drags", Signal::new()?, connection, queue, drags, |_| None)
}

/// What programs offer: what's copied, which isn't of interest here, and what's dragged.
struct Drags {
    _device: WlDataDevice,
    /// Those that aren't one or the other yet, or are over the window, with the kinds of data that
    /// each has.
    offered: Vec<(WlDataOffer, Vec<String>)>,
    /// What's over the window.
    over: Option<Arc<Dragged<Offered>>>,
}

/// What some program offers.
struct Offered {
    offer: WlDataOffer,
    connection: Connection,
    /// What the desktop calls its coming here.
    serial: u32,
    kinds: Vec<String>,
}

impl Offer for Offered {
    fn kinds(&self) -> &[String] {
        &self.kinds
    }

    fn receive(&self, kind: &str) -> Result<PipeReader> {
        let (from, to) = std::io::pipe()?;
        self.offer.receive(kind.into(), to.as_fd());
        self.connection.flush()?;
        Ok(from)
    }

    fn answer(&self, kind: Option<&str>) {
        self.offer.accept(self.serial, kind.map(Into::into));
        let action = match kind {
            Some(_) => DndAction::Copy,
            None => DndAction::None,
        };
        self.offer.set_actions(action, action);
        let _ = self.connection.flush();
    }

    fn finish(&self) {
        self.offer.finish();
        let _ = self.connection.flush();
    }
}

impl Drop for Offered {
    fn drop(&mut self) {
        self.offer.destroy();
        let _ = self.connection.flush();
    }
}

impl Drags {
    fn forget(&mut self, offer: &WlDataOffer) -> Option<Vec<String>> {
        let at = self.offered.iter().position(|(it, _)| it == offer)?;
        Some(self.offered.swap_remove(at).1)
    }
}

impl Dispatch<WlDataDevice, ()> for Drags {
    fn event(
        this: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        connection: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => this.offered.push((id, Vec::new())),
            wl_data_device::Event::Selection { id: Some(offer) } => {
                this.forget(&offer);
                offer.destroy();
            }
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                let kinds = this.forget(&offer).unwrap_or_default();
                debug!(?kinds, "something is dragged over the window");
                let offered = Offered {
                    offer,
                    connection: connection.clone(),
                    serial,
                    kinds,
                };
                this.over.insert(Dragged::new(offered)).over();
            }
            // (The app may be busy, or what it shows may change.)
            wl_data_device::Event::Motion { .. } => {
                if let Some(dragged) = &this.over {
                    dragged.over();
                }
            }
            wl_data_device::Event::Leave => {
                if this.over.take().is_some() {
                    offered::go();
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(dragged) = this.over.take() {
                    dragged.drop();
                }
            }
            _ => {}
        }
    }

    event_created_child!(Self, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for Drags {
    fn event(
        this: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Some((_, kinds)) = this.offered.iter_mut().find(|(it, _)| it == offer)
        {
            kinds.push(mime_type);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Drags {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for Drags {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Drags: WlDataDeviceManager);
delegate_noop!(Drags: Bar);
delegate_noop!(Drags: Bars);
delegate_noop!(Drags: XdgActivationV1);
delegate_noop!(Drags: ignore XdgActivationTokenV1);
