//! The bar at the top of the window, in the theme's colors. On Linux, the desktop draws it, and only
//! KDE takes colors from apps: by a file like those that its own color schemes are in. (Elsewhere,
//! it's light or dark as the theme is: see `theme.rs`.)

use crate::{AppWindow, Theme, stage, tray, wayland, x11};
use anyhow::{Context, Result};
use koeyo_screen::surface::Parent;
use slint::{Color, ComponentHandle};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
};
use tracing::warn;

thread_local! {
    /// The file with the colors that it has.
    static FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Gives it the colors that the window has by now, once there's a window.
pub fn color(window: &AppWindow) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !desktop.split(':').any(|name| name == "KDE") {
        return;
    }
    let Ok(parent) = stage::parent(window) else {
        return;
    };
    let theme = window.global::<Theme>();
    let bar = Bar {
        back: theme.get_panel(),
        text: theme.get_text(),
        // (While another window is in front.)
        dim: theme.get_dim(),
        danger: theme.get_danger(),
    };
    if let Err(e) = put(parent, &bar) {
        warn!("the title bar has the desktop's colors: {e:#}");
    }
}

/// There's no window anymore.
pub fn end() {
    if let Some(file) = FILE.take() {
        let _ = fs::remove_file(file);
    }
}

fn put(parent: Parent, bar: &Bar) -> Result<()> {
    let folder = tray::folder().context("there's no XDG_RUNTIME_DIR")?;
    let file = folder.join(bar.name());
    keep(&file, &bar.scheme())?;
    let name = file.to_str().context("nobody can read where it is")?;
    match parent {
        Parent::Wayland(_, surface) => wayland::color_bar(surface, name)?,
        Parent::X11(_, number) => x11::color_bar(number, name)?,
    }
    // (KDE has read the last one.)
    if let Some(last) = FILE
        .replace(Some(file.clone()))
        .filter(|last| *last != file)
    {
        let _ = fs::remove_file(last);
    }
    Ok(())
}

/// Has the file say that, all of it at any time: on X11, KDE reads it as the window appears again,
/// which is just when this is called.
fn keep(file: &Path, scheme: &str) -> Result<()> {
    if fs::read(file).is_ok_and(|there| there == scheme.as_bytes()) {
        return Ok(());
    }
    let new = file.with_extension("new");
    fs::write(&new, scheme)?;
    fs::rename(new, file)?;
    Ok(())
}

struct Bar {
    back: Color,
    text: Color,
    dim: Color,
    danger: Color,
}

impl Bar {
    /// Each has a file of its own: KDE doesn't look again whether what's in one has changed.
    fn name(&self) -> String {
        let mut name = String::from("koeyo-");
        for it in [self.back, self.text, self.dim, self.danger] {
            name += &format!("{:02x}{:02x}{:02x}", it.red(), it.green(), it.blue());
        }
        name + ".colors"
    }

    fn scheme(&self) -> String {
        let rgb = |it: Color| format!("{},{},{}", it.red(), it.green(), it.blue());
        let (back, text) = (rgb(self.back), rgb(self.text));
        let (dim, danger) = (rgb(self.dim), rgb(self.danger));
        format!(
            "[General]\nName=koeyo\n\n\
             [Colors:Window]\nBackgroundNormal={back}\nForegroundNormal={text}\n\
             ForegroundInactive={dim}\nForegroundNegative={danger}\n\n\
             [WM]\nactiveBackground={back}\nactiveBlend={back}\nactiveForeground={text}\n\
             inactiveBackground={back}\ninactiveBlend={back}\ninactiveForeground={dim}\n"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_theme_has_a_file_of_its_own() {
        let bar = |back| Bar {
            back: Color::from_rgb_u8(back, 0x1d, 0x25),
            text: Color::from_rgb_u8(0xe7, 0xe9, 0xf0),
            dim: Color::from_rgb_u8(1, 2, 3),
            danger: Color::from_rgb_u8(255, 0, 0),
        };
        assert_eq!(bar(0x1b).name(), "koeyo-1b1d25e7e9f0010203ff0000.colors");
        assert_ne!(bar(0x1b).name(), bar(0x1c).name());
        let scheme = bar(0x1b).scheme();
        assert!(
            scheme.contains("[WM]\nactiveBackground=27,29,37\n"),
            "{scheme}"
        );
        assert!(scheme.ends_with("inactiveForeground=1,2,3\n"), "{scheme}");
    }

    #[test]
    fn a_file_that_is_right_is_left_alone() {
        use std::os::unix::fs::MetadataExt;
        let file = std::env::temp_dir().join(format!("koeyo-test-{}.colors", std::process::id()));
        let number = || fs::metadata(&file).unwrap().ino();
        keep(&file, "one").unwrap();
        let first = fs::File::open(&file).unwrap();
        let at_first = number();
        keep(&file, "one").unwrap();
        assert_eq!(number(), at_first);
        // Whoever reads the old one meanwhile has all of it.
        keep(&file, "two").unwrap();
        assert_eq!(std::io::read_to_string(first).unwrap(), "one");
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        fs::remove_file(&file).unwrap();
    }
}
