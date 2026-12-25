//! What winit leaves out on X11.

use anyhow::Result;
use x11rb::{
    connection::Connection as _,
    protocol::xproto::{
        AtomEnum, ConnectionExt as _, EventMask, PropMode, UNMAP_NOTIFY_EVENT, UnmapNotifyEvent,
    },
    wrapper::ConnectionExt as _,
};

/// Tells the desktop that koeyo hid this window. One that's minimized isn't on the screen anyway,
/// so hiding it changes nothing that the desktop would hear of by itself: it would stay in the
/// taskbar.
pub fn withdraw(window: u32) -> Result<()> {
    let (connection, _) = x11rb::connect(None)?;
    let root = connection.get_geometry(window)?.reply()?.root;
    let hidden = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT,
        sequence: 0,
        event: root,
        window,
        from_configure: false,
    };
    let to = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    connection.send_event(false, root, to, hidden)?.check()?;
    Ok(())
}

/// The bar at the top of this window has the colors in that file, if KDE draws it.
pub fn color_bar(window: u32, file: &str) -> Result<()> {
    let (connection, _) = x11rb::connect(None)?;
    let name = connection.intern_atom(false, b"_KDE_NET_WM_COLOR_SCHEME")?;
    let (name, kind) = (name.reply()?.atom, AtomEnum::STRING);
    let mode = PropMode::REPLACE;
    let put = connection.change_property8(mode, window, name, kind, file.as_bytes())?;
    put.check()?;
    connection.flush()?;
    Ok(())
}
