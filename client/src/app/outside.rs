//! What's outside of the window: files, which the user chooses in the system's own dialogs, and the
//! clipboard.

use super::files::{Read, too_large, too_many};
use crate::{AppWindow, pictures};
use anyhow::Result;
use koeyo_common::proto::{FileId, MAX_FILE, MAX_FILES};
use slint::ComponentHandle;
use std::{
    borrow::Cow,
    fs,
    io::{self, Cursor, Read as _},
    path::{Path, PathBuf},
    process::Command,
    thread,
};
use tokio::sync::oneshot;

/// Does something that takes a while, on a thread of its own.
async fn beside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tell, told) = oneshot::channel();
    thread::spawn(move || tell.send(work()));
    told.await.ok()
}

/// Lets the user choose a picture, and makes it ready to be sent.
pub fn choose_picture(
    window: &AppWindow,
    title: &str,
) -> impl Future<Output = Option<Result<Vec<u8>>>> + use<> {
    let dialog = rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Pictures", &["jpg", "jpeg", "png", "webp", "gif"])
        .set_parent(&window.window().window_handle());
    async {
        let chosen = beside(move || Some(pictures::prepare(&dialog.pick_file()?)));
        chosen.await.flatten()
    }
}

/// Lets the user choose files to send.
pub fn choose_files(window: &AppWindow) -> impl Future<Output = Read> + use<> {
    let dialog = rfd::FileDialog::new()
        .set_title("Choose files to send")
        .set_parent(&window.window().window_handle());
    async {
        let chosen = beside(move || read(open(&dialog.pick_files().unwrap_or_default())));
        chosen.await.unwrap_or_default()
    }
}

/// Where the user wants a file saved.
pub struct Place(PathBuf);

/// Asks for that.
pub fn choose_place(
    window: &AppWindow,
    name: String,
) -> impl Future<Output = Option<Place>> + use<> {
    let dialog = rfd::FileDialog::new()
        .set_title("Save the file")
        .set_file_name(name)
        .set_parent(&window.window().window_handle());
    async { Some(Place(beside(move || dialog.save_file()).await??)) }
}

impl Place {
    pub fn save(&self, content: &[u8]) -> Result<(), String> {
        fs::write(&self.0, content).map_err(|e| e.to_string())
    }

    pub fn name(&self) -> Cow<'_, str> {
        let name = self.0.file_name();
        name.map_or_else(Cow::default, |name| name.to_string_lossy())
    }
}

/// Files that are about to be read: their names, each with where to read it from.
pub type Unread = Vec<(String, Result<Box<dyn io::Read + Send>, String>)>;

/// Opens files, unless they're too large. What's open can be read even if it's deleted meanwhile,
/// as programs do with what they unpacked for being dragged somewhere.
pub fn open(paths: &[PathBuf]) -> Unread {
    let open = |path: &PathBuf| {
        let name = path
            .file_name()
            .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
        let file = match fs::metadata(path) {
            Ok(about) if about.is_dir() => Err(format!("{name} is a folder: those aren't sent.")),
            Ok(about) if about.len() > MAX_FILE => Err(too_large(&name)),
            Ok(_) => fs::File::open(path)
                .map(|file| Box::new(file) as _)
                .map_err(|e| format!("{name} can't be read: {e}.")),
            Err(e) => Err(format!("{name} can't be read: {e}.")),
        };
        (name, file)
    };
    let mut files: Unread = paths.iter().take(MAX_FILES).map(open).collect();
    if paths.len() > MAX_FILES {
        files.push((String::new(), Err(too_many())));
    }
    files
}

pub fn read(files: Unread) -> Read {
    let read = |(name, file): (String, Result<Box<dyn io::Read + Send>, String>)| {
        let content = file.and_then(|file| {
            let mut content = Vec::new();
            match file.take(MAX_FILE + 1).read_to_end(&mut content) {
                Ok(_) if content.len() as u64 > MAX_FILE => Err(too_large(&name)),
                Ok(_) => Ok(content),
                Err(e) => Err(format!("{name} can't be read: {e}.")),
            }
        });
        (name, content)
    };
    files.into_iter().map(read).collect()
}

/// The same, without holding up the window.
pub async fn read_soon(files: Unread) -> Read {
    beside(move || read(files)).await.unwrap_or_default()
}

/// Files and pictures in the clipboard, if that's what there is, and not text.
pub fn pasted() -> Option<impl Future<Output = Read> + use<>> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    let paths = clipboard.get().file_list().unwrap_or_default();
    // Some programs copy text with a picture of it too.
    let picture = match paths.is_empty() {
        true if clipboard.get_text().is_ok_and(|text| !text.is_empty()) => return None,
        true => Some(clipboard.get_image().ok()?),
        false => None,
    };
    Some(async {
        let files = beside(move || match picture {
            Some(picture) => vec![("screenshot.png".into(), png(picture))],
            None => read(open(&paths)),
        });
        files.await.unwrap_or_default()
    })
}

/// The clipboard's picture, as a file.
fn png(picture: arboard::ImageData) -> Result<Vec<u8>, String> {
    let (width, height) = (picture.width as u32, picture.height as u32);
    let png = image::RgbaImage::from_raw(width, height, picture.bytes.into_owned());
    let png = png.and_then(|image| {
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).ok()?;
        Some(png.into_inner())
    });
    match png {
        Some(png) if png.len() as u64 > MAX_FILE => Err(too_large("That picture")),
        Some(png) => Ok(png),
        None => Err("That picture can't be sent.".into()),
    }
}

/// Puts a text where Ctrl+V finds it.
pub fn copy(text: String) -> Result<()> {
    arboard::Clipboard::new()?.set_text(text)?;
    Ok(())
}

/// Opens a picture or a video with whatever shows those. `kind` is what its name has to end with.
pub fn open_file(id: FileId, kind: &str, content: &[u8]) -> Result<(), String> {
    let folder = std::env::temp_dir().join("koeyo");
    let path = folder.join(format!("{}.{kind}", id.0));
    let written = fs::create_dir_all(&folder).and_then(|()| fs::write(&path, content));
    written.map_err(|e| format!("The file can't be opened: {e}."))?;
    open_path(&path).map_err(|e| format!("The file can't be opened: {e}."))
}

fn open_path(path: &Path) -> io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    Command::new(program).arg(path).spawn().map(drop)
}
