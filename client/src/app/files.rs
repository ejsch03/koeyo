//! What goes with messages: files that are sent, opened and saved, the clipboard, GIFs,
//! replies, reactions; and pictures for the user, the server and its bot.

use super::{APP, App, Attachment, drops::Drag, is_typing};
use crate::{
    AppWindow, Emoji, GifRow, Hub, Pending, Prefs, Talk, Viewer, log, marks,
    media::{self, Key},
    net::Command,
    pictures,
};
use koeyo_common::proto::*;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    borrow::Cow,
    cell::RefCell,
    fs,
    io::{self, Cursor, Read as _},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    thread,
};
use tokio::sync::oneshot;
use tracing::warn;

/// How large GIFs show in the picker.
const GIF_TILE: (f32, f32) = (137.0, 104.0);

/// How large a file that's about to be sent shows.
const THUMBNAIL: f32 = 48.0;

/// Whose picture is chosen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    Mine,
    Server,
    Bot,
}

pub fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let talk = window.global::<Talk>();
    talk.on_is_typing(|text| is_typing(&text));
    let on = app.clone();
    talk.on_reply(move |id| on.borrow_mut().reply(MessageId(id.into())));
    let on = app.clone();
    talk.on_cancel_reply(move || on.borrow_mut().cancel_reply());
    let on = app.clone();
    talk.on_react(move |id, emoji| on.borrow_mut().react(MessageId(id.into()), &emoji));
    let on = app.clone();
    talk.on_edit(move |id| on.borrow_mut().edit(MessageId(id.into())));
    let on = app.clone();
    talk.on_edit_last(move || on.borrow_mut().edit_last());
    let on = app.clone();
    talk.on_cancel_edit(move || on.borrow_mut().end_edit());
    let on = app.clone();
    talk.on_delete(move |id| on.borrow_mut().ask_delete(MessageId(id.into())));
    let on = app.clone();
    talk.on_copy(move |id| on.borrow().copy(MessageId(id.into())));
    let on = app.clone();
    talk.on_copy_code(move |code| on.borrow().put(code.into()));
    talk.on_in_code(|typed, cursor| {
        let before = typed.get(..usize::try_from(cursor).unwrap_or_default());
        before.is_some_and(marks::is_in_code)
    });
    let on = app.clone();
    talk.on_open_file(move |id| on.borrow_mut().view_file(FileId(id.into())));
    let viewer = window.global::<Viewer>();
    let on = app.clone();
    viewer.on_open_outside(move |id| on.borrow_mut().open_file(FileId(id.into())));
    let on = app.clone();
    viewer.on_save(move |id| save_file(on.clone(), FileId(id.into())));
    let on = app.clone();
    talk.on_save_file(move |id| save_file(on.clone(), FileId(id.into())));
    let on = app.clone();
    talk.on_attach(move || attach(on.clone()));
    let on = app.clone();
    talk.on_unattach(move |tag| on.borrow_mut().unattach(tag));
    let on = app.clone();
    talk.on_paste(move || paste(on.clone()));
    let on = app.clone();
    talk.on_find_gifs(move |words| on.borrow_mut().find_gifs(&words));
    let on = app.clone();
    talk.on_send_gif(move |index| on.borrow_mut().send_gif(index));
    // (Windows only knows the window once the app runs.)
    #[cfg(windows)]
    {
        use slint::winit_030::WinitWindowAccessor;
        let window = window.clone_strong();
        slint::spawn_local(async move {
            if window.window().winit_window().await.is_ok() {
                super::drops::listen(&window);
            }
        })
        .expect("this is the window's thread");
    }
}

/// Lets the user choose a picture, and sends it once it's made into one.
pub fn choose_picture(app: Rc<RefCell<App>>, whose: Whose) {
    let window = app.borrow().window();
    let hub = window.global::<Hub>();
    let busy = match whose {
        Whose::Mine => window.global::<Prefs>().get_picture_busy(),
        Whose::Server | Whose::Bot => hub.get_busy(),
    };
    if busy {
        return;
    }
    let set_busy = move |window: &AppWindow, busy: bool| match whose {
        Whose::Mine => window.global::<Prefs>().set_picture_busy(busy),
        Whose::Server | Whose::Bot => window.global::<Hub>().set_busy(busy),
    };
    set_busy(&window, true);
    let title = match whose {
        Whose::Mine => "Choose your picture",
        Whose::Server => "Choose the server's picture",
        Whose::Bot => "Choose the bot's picture",
    };
    let dialog = rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Pictures", &["jpg", "jpeg", "png", "webp", "gif"])
        .set_parent(&window.window().window_handle());
    let (tell, told) = oneshot::channel();
    thread::spawn(move || {
        let chosen = dialog.pick_file().map(|path| pictures::prepare(&path));
        let _ = tell.send(chosen);
    });
    slint::spawn_local(async move {
        let chosen = told.await.ok().flatten();
        let mut app = app.borrow_mut();
        set_busy(&app.window(), false);
        match chosen {
            Some(Ok(picture)) => app.set_picture(whose, picture),
            // (What's under that is for developers.)
            Some(Err(e)) => app.window().set_notice(e.to_string().into()),
            None => {}
        }
    })
    .expect("this is the window's thread");
}

/// Lets the user choose files to send.
fn attach(app: Rc<RefCell<App>>) {
    let window = app.borrow().window();
    let dialog = rfd::FileDialog::new()
        .set_title("Choose files to send")
        .set_parent(&window.window().window_handle());
    let (tell, told) = oneshot::channel();
    thread::spawn(move || {
        let chosen = dialog.pick_files().unwrap_or_default();
        let _ = tell.send(read(open(&chosen)));
    });
    attach_when_read(app, told);
}

/// Files' names, each with what's in it or why it couldn't be read.
pub type Read = Vec<(String, Result<Vec<u8>, String>)>;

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

pub fn too_large(name: &str) -> String {
    format!(
        "{name} is too large: files go up to {}.",
        log::size(MAX_FILE)
    )
}

pub fn too_many() -> String {
    format!("A message takes up to {MAX_FILES} files.")
}

/// Something is dragged into the window: it goes with the user's message once it's dropped, as long
/// as they see the chat. Returns whether that's so.
pub fn take(drag: Drag) -> bool {
    let app = APP.with(|app| app.borrow().as_ref().and_then(Weak::upgrade));
    let Some(app) = app else { return false };
    let is_seen = {
        // (While it's busy, there's no telling. It's asked again as the mouse moves.)
        let Ok(app) = app.try_borrow() else {
            return false;
        };
        let window = app.window();
        let has_channel = app.chat.as_ref().is_some_and(|chat| chat.current.is_some());
        let is_seen = has_channel && window.get_chat_seen();
        let dropping = is_seen && matches!(drag, Drag::Over);
        window.global::<Talk>().set_dropping(dropping);
        is_seen
    };
    if let Drag::Dropped(files) = drag
        && is_seen
    {
        let (tell, told) = oneshot::channel();
        thread::spawn(move || tell.send(read(files)));
        attach_when_read(app, told);
    }
    is_seen
}

fn attach_when_read(app: Rc<RefCell<App>>, told: oneshot::Receiver<Read>) {
    slint::spawn_local(async move {
        let Ok(read) = told.await else { return };
        let mut app = app.borrow_mut();
        for (name, content) in read {
            match content {
                Ok(content) => app.attach_file(name, content),
                Err(why) => app.window().set_notice(why.into()),
            }
        }
    })
    .expect("this is the window's thread");
}

/// Ctrl+V in the message: files and pictures are sent, text is typed. Whether it was taken.
fn paste(app: Rc<RefCell<App>>) -> bool {
    if app.borrow().chat.is_none() {
        return false;
    }
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return false;
    };
    if let Ok(paths) = clipboard.get().file_list()
        && !paths.is_empty()
    {
        let (tell, told) = oneshot::channel();
        thread::spawn(move || tell.send(read(open(&paths))));
        attach_when_read(app, told);
        return true;
    }
    // Some programs copy text with a picture of it too.
    if clipboard.get_text().is_ok_and(|text| !text.is_empty()) {
        return false;
    }
    let Ok(image) = clipboard.get_image() else {
        return false;
    };
    let (width, height, bytes) = (image.width as u32, image.height as u32, image.bytes);
    let (tell, told) = oneshot::channel();
    let bytes: Vec<u8> = match bytes {
        Cow::Owned(bytes) => bytes,
        Cow::Borrowed(bytes) => bytes.to_vec(),
    };
    thread::spawn(move || {
        let png = image::RgbaImage::from_raw(width, height, bytes).and_then(|image| {
            let mut png = Cursor::new(Vec::new());
            image.write_to(&mut png, image::ImageFormat::Png).ok()?;
            Some(png.into_inner())
        });
        let read = match png {
            Some(png) if png.len() as u64 > MAX_FILE => Err(too_large("That picture")),
            Some(png) => Ok(png),
            None => Err("That picture can't be sent.".into()),
        };
        let _ = tell.send(vec![("screenshot.png".into(), read)]);
    });
    attach_when_read(app, told);
    true
}

/// Asks where to save a file, then gets it.
fn save_file(app: Rc<RefCell<App>>, id: FileId) {
    let (window, name) = {
        let app = app.borrow();
        let name = app.file(id).map(|file| file.name.clone());
        (app.window(), name.unwrap_or_else(|| "file".into()))
    };
    let dialog = rfd::FileDialog::new()
        .set_title("Save the file")
        .set_file_name(&name)
        .set_parent(&window.window().window_handle());
    let (tell, told) = oneshot::channel();
    thread::spawn(move || tell.send(dialog.save_file()));
    slint::spawn_local(async move {
        let Ok(Some(path)) = told.await else { return };
        let mut app = app.borrow_mut();
        app.saving.insert(id, path);
        app.command(Command::Fetch(Fetch::File(id)));
    })
    .expect("this is the window's thread");
}

/// What a picture's file name ends with, from what it holds: never from what it's called.
fn picture_extension(content: &[u8]) -> Option<&'static str> {
    match content {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xff, 0xd8, 0xff, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("webp"),
        _ => None,
    }
}

/// Opens a picture with whatever shows pictures.
fn open_picture(id: FileId, content: &[u8]) -> Result<(), String> {
    let extension =
        picture_extension(content).ok_or("Only pictures open here: save it instead.")?;
    let folder = std::env::temp_dir().join("koeyo");
    let path = folder.join(format!("{}.{extension}", id.0));
    let written = fs::create_dir_all(&folder).and_then(|()| fs::write(&path, content));
    written.map_err(|e| format!("The picture can't be opened: {e}."))?;
    open_path(&path).map_err(|e| format!("The picture can't be opened: {e}."))
}

fn open_path(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer");
    #[cfg(not(windows))]
    let mut command = std::process::Command::new("xdg-open");
    command.arg(path).spawn().map(|_| ())
}

impl App {
    /// A file that came with a message the user has seen.
    fn file(&self, id: FileId) -> Option<&File> {
        let chat = self.chat.as_ref()?;
        chat.logs.values().find_map(|log| log.file(id))
    }

    /// The user chose a picture, which is ready to be sent.
    fn set_picture(&mut self, whose: Whose, picture: Vec<u8>) {
        if self.chat.is_none() {
            return;
        }
        // It shows as soon as the server says it's set.
        let id = PictureId::of(&picture);
        self.pictures
            .borrow_mut()
            .arrived(id, Some(picture.clone()));
        self.tell(match whose {
            Whose::Mine => ToServer::SetPicture(Some(picture)),
            Whose::Server => ToServer::SetServerIcon(Some(picture)),
            Whose::Bot => ToServer::SetBotPicture(Some(picture)),
        });
    }

    /// The user wants to say something else in a message of theirs: it's typed where others are.
    fn edit(&mut self, message: MessageId) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let found = chat.current.and_then(|c| chat.logs.get(&c)?.get(message));
        let Some(found) = found.filter(|m| m.author.id == chat.me.id && m.card.is_none()) else {
            return;
        };
        let body = found.body.clone();
        chat.reply = None;
        if chat.editing.is_none() {
            chat.set_aside = window.get_draft().into();
        }
        chat.editing = Some(message);
        let talk = window.global::<Talk>();
        talk.set_replying("".into());
        talk.set_editing(true);
        window.invoke_write(body.into());
    }

    fn edit_last(&mut self) {
        let Some(chat) = &self.chat else { return };
        let log = chat.current.and_then(|c| chat.logs.get(&c));
        if let Some(last) = log.and_then(|log| log.last_of(chat.me.id)).map(|m| m.id) {
            self.edit(last);
        }
    }

    /// The user is done with that: what they were typing before is there again.
    pub(super) fn end_edit(&mut self) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        if chat.editing.take().is_none() {
            return;
        }
        window.global::<Talk>().set_editing(false);
        window.invoke_write(std::mem::take(&mut chat.set_aside).into());
        self.suggest("", 0);
    }

    /// What the user typed takes the place of what their message says. Without anything, they're
    /// asked whether to delete it.
    pub(super) fn finish_edit(&mut self, message: MessageId, typed: &str) {
        let window = self.window();
        let Some(chat) = &self.chat else { return };
        let found = chat.current.and_then(|c| chat.logs.get(&c)?.get(message));
        let Some(found) = found else {
            return self.end_edit();
        };
        let empty = typed.trim().is_empty();
        let body = match empty && !found.files.is_empty() {
            true => Ok(String::new()),
            false => clean_body(typed),
        };
        match body {
            _ if empty && found.files.is_empty() => {
                self.end_edit();
                self.ask_delete(message);
            }
            Err(why) => window.set_notice(why.to_string().into()),
            Ok(body) => {
                window.set_notice("".into());
                if body != found.body {
                    if body.len() > found.body.len() {
                        window.invoke_follow_next();
                    }
                    self.tell(ToServer::Edit { message, body });
                }
                self.end_edit();
                window.invoke_follow();
            }
        }
    }

    fn reply(&mut self, message: MessageId) {
        self.end_edit();
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let author = chat.current.and_then(|c| chat.logs.get(&c)?.get(message));
        let Some(author) = author.map(|m| m.author.name.clone()) else {
            return;
        };
        chat.reply = Some(message);
        window.global::<Talk>().set_replying(author.into());
        window.invoke_focus_text();
    }

    fn cancel_reply(&mut self) {
        if let Some(chat) = &mut self.chat {
            chat.reply = None;
        }
        self.window().global::<Talk>().set_replying("".into());
    }

    /// Reacts with `emoji`, or takes it back if the user did already.
    fn react(&mut self, message: MessageId, emoji: &str) {
        if self.toggle_reaction(message, emoji) == Some(true) {
            self.window().invoke_follow_next();
            self.settings.reacted(emoji);
            self.save();
            self.show_favorites();
        }
    }

    /// Those that the user reacts with most are offered first.
    pub(super) fn show_favorites(&self) {
        let favorites = self
            .settings
            .favorites()
            .into_iter()
            .map(SharedString::from);
        let window = self.window();
        window
            .global::<Emoji>()
            .set_favorites(ModelRc::new(favorites.collect::<VecModel<_>>()));
    }

    /// Whether the user reacts with that now, if the message is there.
    fn toggle_reaction(&self, message: MessageId, emoji: &str) -> Option<bool> {
        let chat = self.chat.as_ref()?;
        let found = chat.current.and_then(|c| chat.logs.get(&c)?.get(message))?;
        let mine = found
            .reactions
            .iter()
            .any(|r| r.emoji == emoji && r.by.contains(&chat.me.id));
        self.tell(ToServer::React {
            message,
            emoji: emoji.into(),
            on: !mine,
        });
        Some(!mine)
    }

    /// Copies what a message says.
    fn copy(&self, message: MessageId) {
        let Some(chat) = &self.chat else { return };
        let Some(found) = chat.current.and_then(|c| chat.logs.get(&c)?.get(message)) else {
            return;
        };
        let text = match &found.card {
            Some(card) => [card.title.clone()]
                .into_iter()
                .chain(card.lines.iter().cloned())
                .collect::<Vec<_>>()
                .join("\n"),
            None => found.body.clone(),
        };
        self.put(text);
    }

    /// Puts a text where Ctrl+V finds it.
    fn put(&self, text: String) {
        let copied = arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text));
        match copied {
            Ok(()) => self.toast("Copied."),
            Err(e) => warn!("can't copy: {e}"),
        }
    }

    /// A picture shows large, in the middle of the window; other files open as they did.
    fn view_file(&mut self, id: FileId) {
        let Some((w, h, name)) = self
            .file(id)
            .and_then(|file| Some((file.image?.0, file.image?.1, file.name.clone())))
        else {
            return self.open_file(id);
        };
        let window = self.window();
        let scale = window.window().scale_factor();
        let size = window.window().size().to_logical(scale);
        let room = (size.width * 0.85, size.height * 0.85 - 44.0);
        let physical =
            |(w, h): (f32, f32)| ((w * scale).round() as u32, (h * scale).round() as u32);
        let (large_w, large_h) = media::viewed_size(w, h, room);
        let small = self.media.slot(
            Key::File(id),
            physical(media::shown_size(w, h, media::MOST_SHOWN)),
        );
        let large = self.media.large(id, physical((large_w, large_h)));
        let viewer = window.global::<Viewer>();
        viewer.set_file(id.0 as i32);
        viewer.set_name(name.into());
        viewer.set_small(small as i32);
        viewer.set_large(large as i32);
        viewer.set_width(large_w);
        viewer.set_height(large_h);
        viewer.set_shown(true);
        self.ask_for_pictures();
    }

    fn open_file(&mut self, id: FileId) {
        if self.opening.insert(id) {
            self.command(Command::Fetch(Fetch::File(id)));
        }
    }

    /// A file or a GIF came, if there is one.
    pub(super) fn fetched(&mut self, fetch: Fetch, content: Option<Vec<u8>>) {
        if let Fetch::File(id) = fetch {
            if self.opening.remove(&id) {
                let opened = match &content {
                    Some(content) => open_picture(id, content),
                    None => Err("That file is gone.".into()),
                };
                if let Err(why) = opened {
                    self.window().set_notice(why.into());
                }
            }
            if let Some(path) = self.saving.remove(&id) {
                let saved = match &content {
                    Some(content) => fs::write(&path, content).map_err(|e| e.to_string()),
                    None => Err("it's gone".into()),
                };
                match saved {
                    Ok(()) => {
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                        self.toast(&format!("Saved {}.", name.unwrap_or_default()));
                    }
                    Err(why) => {
                        self.window()
                            .set_notice(format!("The file wasn't saved: {why}.").into());
                    }
                }
            }
        }
        self.media.arrived(&fetch, content);
    }

    /// A file that's to be sent with the next message, which is sent already.
    fn attach_file(&mut self, name: String, content: Vec<u8>) {
        let window = self.window();
        let scale = self.pictures.borrow().scale();
        let Some(chat) = &mut self.chat else { return };
        if chat.attachments.len() >= MAX_FILES {
            window.set_notice(too_many().into());
            return;
        }
        let size = content.len() as u64;
        if size > MAX_FILE {
            window.set_notice(too_large(&name).into());
            return;
        }
        let tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        let thumbnail = (THUMBNAIL * scale).round() as u32;
        let slot = match picture_extension(&content) {
            Some(_) => self.media.local(content.clone(), (thumbnail, thumbnail)) as i32,
            None => -1,
        };
        let name = clean_file_name(&name);
        let attachment = Attachment {
            tag,
            name: name.clone(),
            size,
            slot,
            file: None,
            failed: false,
        };
        chat.attachment_rows.push(pending_row(&attachment));
        chat.attachments.push(attachment);
        window.invoke_focus_text();
        self.command(Command::Upload { tag, name, content });
    }

    fn unattach(&mut self, tag: i32) {
        let Some(chat) = &mut self.chat else { return };
        let Some(i) = chat.attachments.iter().position(|a| a.tag as i32 == tag) else {
            return;
        };
        let attachment = chat.attachments.remove(i);
        chat.attachment_rows.remove(i);
        if let Ok(slot) = usize::try_from(attachment.slot) {
            self.media.forget(slot);
        }
    }

    /// The server took a file, or didn't.
    pub(super) fn uploaded(&mut self, tag: u32, file: Result<File, Refusal>) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let Some(i) = chat.attachments.iter().position(|a| a.tag == tag) else {
            return;
        };
        let attachment = &mut chat.attachments[i];
        match file {
            Ok(file) => attachment.file = Some(file.id),
            Err(why) => {
                attachment.failed = true;
                let notice = format!("{} wasn't sent. {why}", attachment.name);
                window.set_notice(notice.into());
            }
        }
        chat.attachment_rows
            .set_row_data(i, pending_row(attachment));
    }

    fn find_gifs(&mut self, words: &str) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let words = one_line(words, MAX_SEARCH);
        // (Popular ones show without words, and stay.)
        if words == chat.gif_words && !chat.gifs.is_empty() {
            return;
        }
        chat.gif_words = words.clone();
        let talk = window.global::<Talk>();
        talk.set_gifs_busy(true);
        talk.set_gifs_note("".into());
        self.tell(ToServer::FindGifs(words));
    }

    pub(super) fn found_gifs(&mut self, words: String, found: Result<Vec<Gif>, String>) {
        let window = self.window();
        let scale = self.pictures.borrow().scale();
        let Some(chat) = &mut self.chat else { return };
        // The user typed more since.
        if words != chat.gif_words {
            return;
        }
        let talk = window.global::<Talk>();
        talk.set_gifs_busy(false);
        let gifs = found.unwrap_or_else(|why| {
            talk.set_gifs_note(why.into());
            Vec::new()
        });
        if gifs.is_empty() && talk.get_gifs_note().is_empty() {
            talk.set_gifs_note("No GIFs were found for that.".into());
        }
        let tile = (
            (GIF_TILE.0 * scale).round() as u32,
            (GIF_TILE.1 * scale).round() as u32,
        );
        let row = |gif: &Gif| GifRow {
            slot: self.media.slot(Key::Gif(gif.id.clone()), tile) as i32,
            title: gif.title.as_str().into(),
            width: GIF_TILE.0,
            height: GIF_TILE.1,
        };
        let rows: Vec<GifRow> = gifs.iter().map(row).collect();
        talk.set_gifs(ModelRc::new(VecModel::from(rows)));
        chat.gifs = gifs;
    }

    fn send_gif(&mut self, index: i32) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let gif = usize::try_from(index).ok().and_then(|i| chat.gifs.get(i));
        let (Some(gif), Some(channel)) = (gif, chat.current) else {
            return;
        };
        let message = ToServer::PostGif {
            channel,
            gif: gif.id.clone(),
            reply: chat.reply.take(),
        };
        let talk = window.global::<Talk>();
        talk.set_gifs_shown(false);
        talk.set_replying("".into());
        self.tell(message);
        window.invoke_follow_next();
        window.invoke_focus_text();
    }
}

fn pending_row(attachment: &Attachment) -> Pending {
    Pending {
        tag: attachment.tag as i32,
        name: attachment.name.as_str().into(),
        size: log::size(attachment.size).into(),
        slot: attachment.slot,
        done: attachment.file.is_some(),
        failed: attachment.failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_known_by_what_they_hold() {
        assert_eq!(picture_extension(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(picture_extension(b"\xff\xd8\xff\xe0...."), Some("jpg"));
        assert_eq!(picture_extension(b"GIF89a......"), Some("gif"));
        assert_eq!(picture_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        for not in [&b"MZ\x90\0"[..], b"PK\x03\x04", b"", b"RIFF\0\0\0\0WAVE"] {
            assert_eq!(picture_extension(not), None);
        }
    }
}
