//! Letting a viewer control what's shared, with their own mouse and keyboard: [`take`] is the
//! viewer's side, which catches what those do, and [`act`] the sharer's, which does the same here.
//! What goes between them is [`koeyo_common::input`], as on Windows.

pub mod act;
mod devices;
mod keys;
pub mod take;

use std::sync::atomic::AtomicBool;

/// Whether a viewer's mouse and keyboard do something here now. What they do looks like what the
/// user does, so it isn't passed on to whom the user controls meanwhile: two who control each
/// other would never hear the end of it.
static USED: AtomicBool = AtomicBool::new(false);
