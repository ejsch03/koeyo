//! Letting a viewer control what's shared, with their own mouse and keyboard (as remdes does it):
//! [`take`] is the viewer's side, which catches what those do, and [`act`] the sharer's, which
//! does the same here. What goes between them is [`koeyo_common::input`].

pub mod act;
mod keys;
pub mod take;

use koeyo_common::input::Shape;
use windows::{Win32::UI::WindowsAndMessaging::*, core::PCWSTR};

/// What koeyo's own input is marked with, which it doesn't pass on: two who control each other
/// would never hear the end of it.
const MARK: usize = 0x6b6f_6579;

/// Windows' own pointers.
const SHAPES: [(Shape, PCWSTR); 14] = [
    (Shape::Arrow, IDC_ARROW),
    (Shape::Text, IDC_IBEAM),
    (Shape::Hand, IDC_HAND),
    (Shape::Wait, IDC_WAIT),
    (Shape::Busy, IDC_APPSTARTING),
    (Shape::Cross, IDC_CROSS),
    (Shape::Help, IDC_HELP),
    (Shape::No, IDC_NO),
    (Shape::Move, IDC_SIZEALL),
    (Shape::Vertical, IDC_SIZENS),
    (Shape::Horizontal, IDC_SIZEWE),
    (Shape::Falling, IDC_SIZENWSE),
    (Shape::Rising, IDC_SIZENESW),
    (Shape::Up, IDC_UPARROW),
];

/// What Windows knows a pointer by.
pub(crate) fn cursor(shape: Shape) -> Option<HCURSOR> {
    let (_, name) = SHAPES.iter().find(|(known, _)| *known == shape)?;
    unsafe { LoadCursorW(None, *name) }.ok()
}
