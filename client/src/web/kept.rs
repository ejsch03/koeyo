//! What the browser keeps for this page: as `settings.rs` has files, by the same names.

use super::page::{self, said};
use std::{
    io,
    path::{Path, PathBuf},
};
use web_sys::Storage;

pub fn path() -> Option<PathBuf> {
    // (Not if the user has the browser keep nothing.)
    storage().is_ok().then(|| "koeyo/client.toml".into())
}

fn storage() -> io::Result<Storage> {
    let storage = page::window().local_storage();
    let storage = storage.map_err(|e| io::Error::other(said(&e)))?;
    storage.ok_or_else(|| io::Error::other("the browser keeps nothing for this page"))
}

pub fn read(path: &Path) -> io::Result<Option<String>> {
    let kept = storage()?.get_item(&path.to_string_lossy());
    let kept = kept.map_err(|e| io::Error::other(said(&e)))?;
    // (What the user calls others is in it.)
    super::fonts::see(kept.as_deref().unwrap_or_default());
    Ok(kept)
}

pub fn write(path: &Path, text: &str) -> io::Result<()> {
    let kept = storage()?.set_item(&path.to_string_lossy(), text);
    kept.map_err(|e| io::Error::other(said(&e)))
}

pub fn set_aside(path: &Path, aside: &Path) -> io::Result<()> {
    if let Some(text) = read(path)? {
        write(aside, &text)?;
        storage()?.remove_item(&path.to_string_lossy()).ok();
    }
    Ok(())
}
