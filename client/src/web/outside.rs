//! What's outside of the page: files, which the user chooses in the browser's own dialogs, or drags
//! here, and the clipboard.

use super::files::{self, Drag, Read, too_large, too_many};
use crate::{
    AppWindow, pictures,
    web::{
        page::{self, hear, said},
        platform,
    },
};
use anyhow::{Result, anyhow};
use js_sys::{Array, Uint8Array};
use koeyo_common::proto::{FileId, MAX_FILE, MAX_FILES};
use std::{borrow::Cow, cell::Cell, rc::Rc};
use tokio::sync::oneshot;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, BlobPropertyBag, DataTransfer, DragEvent, Event, File, FileList, HtmlAnchorElement,
    HtmlInputElement, Url,
};

/// Files that are about to be read: their names, each with where to read it from.
pub type Unread = Vec<(String, Result<File, String>)>;

/// Those that a page is given, unless they're too large, or too many.
fn open(files: Option<FileList>) -> Unread {
    let all = files.as_ref().map_or(0, FileList::length);
    let files = (0..all).filter_map(|i| files.as_ref()?.get(i));
    let mut files: Unread = files
        .take(MAX_FILES)
        .map(|file| {
            let name = file.name();
            crate::web::fonts::see(&name);
            match file.size() > MAX_FILE as f64 {
                true => (name.clone(), Err(too_large(&name))),
                false => (name, Ok(file)),
            }
        })
        .collect();
    if all as usize > MAX_FILES {
        files.push((String::new(), Err(too_many())));
    }
    files
}

pub async fn read_soon(files: Unread) -> Read {
    let mut read = Vec::new();
    for (name, file) in files {
        let content = match file {
            Ok(file) => match content(&file).await {
                Ok(content) => Ok(content),
                // (A folder that's dragged here looks like a file, but can't be read.)
                Err(e) => Err(format!("{name} can't be read: {}.", said(&e))),
            },
            Err(why) => Err(why),
        };
        read.push((name, content));
    }
    read
}

async fn content(file: &File) -> Result<Vec<u8>, JsValue> {
    let content = JsFuture::from(file.array_buffer()).await?;
    Ok(Uint8Array::new(&content).to_vec())
}

/// Lets the user choose files: at once, for browsers only let a page do that because of a click.
fn choose(kinds: &str, many: bool) -> impl Future<Output = Option<FileList>> + use<> {
    let input: HtmlInputElement = page::document()
        .create_element("input")
        .expect("pages have inputs")
        .unchecked_into();
    input.set_type("file");
    input.set_accept(kinds);
    input.set_multiple(many);
    let (tell, chosen) = oneshot::channel();
    let tell = Rc::new(Cell::new(Some(tell)));
    for name in ["change", "cancel"] {
        let (tell, chosen) = (tell.clone(), input.clone());
        hear(&input, name, move |_: Event| {
            if let Some(tell) = tell.take() {
                let _ = tell.send(chosen.files());
            }
        });
    }
    input.click();
    async move {
        let chosen = chosen.await.ok().flatten();
        // (Until then, nothing else has it.)
        drop(input);
        chosen.filter(|chosen| chosen.length() > 0)
    }
}

/// Lets the user choose a picture, and makes it ready to be sent.
pub fn choose_picture(
    _window: &AppWindow,
    _title: &str,
) -> impl Future<Output = Option<Result<Vec<u8>>>> + use<> {
    let chosen = choose("image/jpeg,image/png,image/webp,image/gif", false);
    async {
        let file = chosen.await?.get(0)?;
        let content = content(&file).await;
        let content = content.map_err(|e| anyhow!("That file can't be read: {}.", said(&e)));
        Some(content.and_then(|content| pictures::from_file(&content)))
    }
}

/// Lets the user choose files to send.
pub fn choose_files(_window: &AppWindow) -> impl Future<Output = Read> + use<> {
    let chosen = choose("", true);
    async { read_soon(open(chosen.await)).await }
}

/// Where the user wants a file saved: wherever the browser saves them, by this name.
pub struct Place(String);

pub fn choose_place(
    _window: &AppWindow,
    name: String,
) -> impl Future<Output = Option<Place>> + use<> {
    std::future::ready(Some(Place(name)))
}

impl Place {
    pub fn save(&self, content: &[u8]) -> Result<(), String> {
        let link = Address::of(content, "application/octet-stream")?;
        let anchor: HtmlAnchorElement = page::document()
            .create_element("a")
            .expect("pages have links")
            .unchecked_into();
        anchor.set_href(&link.0);
        anchor.set_download(&self.0);
        anchor.click();
        link.forget_later();
        Ok(())
    }

    pub fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.0)
    }
}

/// An address for something that only this page has.
struct Address(String);

/// How long whoever opens it has to do so.
const OPENED: i32 = 60_000;

impl Address {
    fn of(content: &[u8], kind: &str) -> Result<Self, String> {
        let about = BlobPropertyBag::new();
        about.set_type(kind);
        let content = Array::of1(&Uint8Array::from(content));
        Blob::new_with_u8_array_sequence_and_options(&content, &about)
            .and_then(|blob| Url::create_object_url_with_blob(&blob))
            .map(Self)
            .map_err(|e| said(&e))
    }

    fn forget_later(self) {
        page::after(OPENED, move || {
            let _ = Url::revoke_object_url(&self.0);
        });
    }
}

/// Files and pictures in the clipboard. (Browsers tell of those by themselves, once the user
/// pastes: see [`take`].)
pub fn pasted() -> Option<std::future::Ready<Read>> {
    None
}

/// Puts a text where Ctrl+V finds it.
pub fn copy(text: String) -> Result<()> {
    crate::web::copy(&text);
    Ok(())
}

/// Opens a picture or a video in another tab. `kind` is what its name has to end with.
pub fn open_file(_id: FileId, kind: &str, content: &[u8]) -> Result<(), String> {
    let kind = match kind {
        "jpg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "webm" | "mkv" => "video/webm",
        _ => "video/mp4",
    };
    let address = Address::of(content, kind)?;
    let opened = page::window().open_with_url_and_target(&address.0, "_blank");
    address.forget_later();
    match opened {
        Ok(Some(_)) => Ok(()),
        _ => Err("Your browser kept it from opening in another tab.".into()),
    }
}

/// Files that were pasted go with the user's message. Whether there were any.
pub fn take(data: &DataTransfer) -> bool {
    let pasted = open(data.files());
    !pasted.is_empty() && files::take(Drag::Dropped(pasted))
}

/// Hears of files that are dragged into the page. (Whatever koeyo doesn't take, the browser is not
/// to open in its place.)
pub fn listen() {
    let has_files = |event: &DragEvent| {
        let kinds = event.data_transfer().map(|data| data.types());
        kinds.is_some_and(|kinds| kinds.includes(&"Files".into(), 0))
    };
    let window = page::window();
    for name in ["dragenter", "dragover"] {
        hear(&window, name, move |event: DragEvent| {
            event.prevent_default();
            let is_taken = has_files(&event) && files::take(Drag::Over);
            if let Some(data) = event.data_transfer() {
                data.set_drop_effect(if is_taken { "copy" } else { "none" });
            }
            platform::page().turn();
        });
    }
    hear(&window, "dragleave", move |event: DragEvent| {
        // (It says so of each part of the page. Only the last one has nothing after it.)
        if event.related_target().is_none() {
            files::take(Drag::Gone);
            platform::page().turn();
        }
    });
    hear(&window, "drop", move |event: DragEvent| {
        event.prevent_default();
        files::take(Drag::Gone);
        if has_files(&event)
            && let Some(data) = event.data_transfer()
        {
            files::take(Drag::Dropped(open(data.files())));
        }
        platform::page().turn();
    });
}
