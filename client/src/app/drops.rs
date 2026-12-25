//! Files and pictures that are dragged into the window from other programs.
//!
//! On Windows, koeyo hears of them itself. winit would too, but only of files that are on the disk:
//! the pictures of Chrome's pages aren't, nor is what's attached to mail in Outlook.

#[cfg(windows)]
pub use imp::listen;

/// On Wayland, `wayland.rs` hears of them.
#[cfg(target_os = "linux")]
pub mod offered;

use super::files::Unread;

/// What happens to something that's dragged.
pub enum Drag {
    /// It's over the window, and there's something in it to send.
    Over,
    /// It left the window, or can't be dropped there.
    Gone,
    Dropped(Unread),
}

/// Hears what winit tells of drags, one file at a time. (It only does with X11.)
#[cfg(not(windows))]
pub fn hear(event: &slint::winit_030::winit::event::WindowEvent) {
    use super::files;
    use slint::{Timer, winit_030::winit::event::WindowEvent};
    use std::{cell::RefCell, path::PathBuf, time::Duration};

    thread_local! {
        /// Those that were dropped together, as far as they were told.
        static DROPPED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }
    match event {
        WindowEvent::HoveredFile(_) => {
            files::take(Drag::Over);
        }
        WindowEvent::HoveredFileCancelled => {
            files::take(Drag::Gone);
        }
        WindowEvent::DroppedFile(path) => {
            let is_first = DROPPED.with_borrow_mut(|dropped| {
                dropped.push(path.clone());
                dropped.len() == 1
            });
            if is_first {
                Timer::single_shot(Duration::ZERO, || {
                    files::take(Drag::Gone);
                    files::take(Drag::Dropped(files::open(&DROPPED.take())));
                });
            }
        }
        _ => {}
    }
}

#[cfg(windows)]
mod imp {
    use super::Drag;
    use crate::{
        AppWindow,
        app::files::{self, Unread, too_large},
        stage,
    };
    use anyhow::{Context, Result, bail};
    use koeyo_common::proto::{MAX_FILE, MAX_FILES};
    use std::{
        cell::Cell, ffi::OsString, io::Cursor, os::windows::ffi::OsStringExt, path::PathBuf, slice,
    };
    use tracing::{debug, warn};
    use windows::{
        Win32::{
            Foundation::{HWND, POINT, POINTL, S_OK},
            Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY,
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC,
                    IDataObject, IStream, STGMEDIUM, STREAM_SEEK_SET, TYMED, TYMED_HGLOBAL,
                    TYMED_ISTREAM,
                },
                DataExchange::RegisterClipboardFormatW,
                Memory::{GlobalLock, GlobalSize, GlobalUnlock},
                Ole::{
                    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
                    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium,
                    RevokeDragDrop,
                },
                SystemServices::MODIFIERKEYS_FLAGS,
            },
            UI::{
                Shell::{
                    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CLSID_DragDropHelper,
                    DragQueryFileW, FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW, HDROP,
                    IDropTargetHelper,
                },
                WindowsAndMessaging::SetForegroundWindow,
            },
        },
        core::{PCWSTR, Ref, implement},
    };

    /// Hears of what's dragged into the window from now on, instead of winit.
    pub fn listen(window: &AppWindow) {
        if let Err(e) = try_listen(window) {
            warn!("nothing can be dropped on the window: {e:#}");
        }
    }

    fn try_listen(window: &AppWindow) -> Result<()> {
        let window = stage::handle(window)?;
        let helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) };
        let target: IDropTarget = Target {
            window,
            helper: helper.ok(),
            has_files: Cell::new(false),
            tell: Box::new(files::take),
        }
        .into();
        unsafe {
            // (There's only one for each window.)
            if let Err(e) = RevokeDragDrop(window) {
                debug!("winit doesn't hear of what's dropped: {e}");
            }
            RegisterDragDrop(window, &target)?;
        }
        Ok(())
    }

    /// Where Windows says what's dragged over the window.
    #[implement(IDropTarget)]
    struct Target {
        window: HWND,
        /// Goes on showing it beside the mouse, as it does over Explorer's windows.
        helper: Option<IDropTargetHelper>,
        /// There are any in what's over the window.
        has_files: Cell<bool>,
        /// Returns whether it's taken, or would be.
        tell: Box<dyn Fn(Drag) -> bool>,
    }

    impl Target {
        /// What dropping it would do, of what it `may`. Nothing here changes what's dragged.
        fn over(&self, may: DROPEFFECT) -> DROPEFFECT {
            let effect = [DROPEFFECT_COPY, DROPEFFECT_LINK]
                .into_iter()
                .find(|&effect| self.has_files.get() && may.contains(effect));
            match effect {
                Some(effect) if (self.tell)(Drag::Over) => effect,
                _ => DROPEFFECT_NONE,
            }
        }
    }

    impl IDropTarget_Impl for Target_Impl {
        fn DragEnter(
            &self,
            data: Ref<IDataObject>,
            _: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            self.has_files.set(data.as_ref().is_some_and(has_files));
            // SAFETY: that's where Windows wants to know it.
            let effect = unsafe { &mut *effect };
            *effect = self.over(*effect);
            if let Some(helper) = &self.helper {
                let _ =
                    unsafe { helper.DragEnter(self.window, data.as_ref(), &point(at), *effect) };
            }
            Ok(())
        }

        fn DragOver(
            &self,
            _: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            // SAFETY: as above.
            let effect = unsafe { &mut *effect };
            *effect = self.over(*effect);
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragOver(&point(at), *effect) };
            }
            Ok(())
        }

        fn DragLeave(&self) -> windows::core::Result<()> {
            (self.tell)(Drag::Gone);
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.DragLeave() };
            }
            Ok(())
        }

        fn Drop(
            &self,
            data: Ref<IDataObject>,
            _: MODIFIERKEYS_FLAGS,
            at: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> windows::core::Result<()> {
            // SAFETY: as above.
            let effect = unsafe { &mut *effect };
            *effect = self.over(*effect);
            if let Some(helper) = &self.helper {
                let _ = unsafe { helper.Drop(data.as_ref(), &point(at), *effect) };
            }
            (self.tell)(Drag::Gone);
            if let Some(data) = data.as_ref()
                && *effect != DROPEFFECT_NONE
            {
                (self.tell)(Drag::Dropped(files_in(data)));
                // What the user types next is for the message, and Enter sends it.
                let _ = unsafe { SetForegroundWindow(self.window) };
            }
            Ok(())
        }
    }

    fn point(at: &POINTL) -> POINT {
        POINT { x: at.x, y: at.y }
    }

    /// What's asked for: that kind of data, of the file with that `index` if it's of only one.
    fn format(kind: u16, index: i32, by: TYMED) -> FORMATETC {
        FORMATETC {
            cfFormat: kind,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: by.0 as u32,
            ..Default::default()
        }
    }

    fn named(name: PCWSTR) -> u16 {
        // (The numbers of all that have a name fit.)
        unsafe { RegisterClipboardFormatW(name) as u16 }
    }

    /// Files on the disk.
    fn on_disk() -> FORMATETC {
        format(CF_HDROP.0, -1, TYMED_HGLOBAL)
    }

    /// The names of files that aren't on the disk.
    fn names() -> FORMATETC {
        format(named(CFSTR_FILEDESCRIPTORW), -1, TYMED_HGLOBAL)
    }

    fn has_files(data: &IDataObject) -> bool {
        [on_disk(), names()]
            .iter()
            .any(|format| unsafe { data.QueryGetData(format) } == S_OK)
    }

    /// Those that were dropped. (What has none after all says so.)
    fn files_in(data: &IDataObject) -> Unread {
        let paths = paths(data).unwrap_or_default();
        if !paths.is_empty() {
            return files::open(&paths);
        }
        held(data).unwrap_or_else(|e| {
            warn!("can't read what was dropped: {e:#}");
            vec![(String::new(), Err("That can't be sent.".into()))]
        })
    }

    fn paths(data: &IDataObject) -> Result<Vec<PathBuf>> {
        let medium = Medium::of(data, &on_disk())?;
        let list = HDROP(medium.global()?.0);
        let count = unsafe { DragQueryFileW(list, u32::MAX, None) };
        let path = |i| {
            let len = unsafe { DragQueryFileW(list, i, None) } as usize;
            let mut path = vec![0; len + 1];
            unsafe { DragQueryFileW(list, i, Some(&mut path)) };
            PathBuf::from(OsString::from_wide(&path[..len]))
        };
        Ok((0..count).map(path).collect())
    }

    /// Files that whoever they're dragged from holds. They're read at once, as they may not be there
    /// afterwards.
    fn held(data: &IDataObject) -> Result<Unread> {
        const SIZE: usize = size_of::<FILEDESCRIPTORW>();
        let medium = Medium::of(data, &names())?;
        let bytes = medium.bytes()?;
        let (count, rest) = bytes.split_first_chunk().context("there are no names")?;
        let count = u32::from_ne_bytes(*count) as usize;
        let mut files = Unread::new();
        let (abouts, _) = rest.as_chunks::<SIZE>();
        for (i, about) in (0..).zip(abouts.iter().take(count)) {
            // SAFETY: it's as long, and plain numbers.
            let about: FILEDESCRIPTORW =
                unsafe { about.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
            let has = |flag: i32| about.dwFlags & flag as u32 != 0;
            if has(FD_ATTRIBUTES.0) && about.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                continue;
            }
            if files.len() == MAX_FILES {
                files.push((String::new(), Err(files::too_many())));
                break;
            }
            // (What's in a folder has that before its name.)
            let name = about.cFileName;
            let name = String::from_utf16_lossy(name.split(|&c| c == 0).next().unwrap_or_default());
            let name = name
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or_default()
                .to_owned();
            let size = u64::from(about.nFileSizeHigh) << 32 | u64::from(about.nFileSizeLow);
            let content = content(data, i, has(FD_FILESIZE.0).then_some(size));
            let content = match content {
                Ok(Some(content)) => Ok(Box::new(Cursor::new(content)) as _),
                Ok(None) => Err(too_large(&name)),
                Err(e) => Err(format!("{name} can't be read: {e:#}.")),
            };
            files.push((name, content));
        }
        if files.is_empty() {
            bail!("there are no files in it");
        }
        Ok(files)
    }

    /// What's in the file with that `index`, unless that's more than files may have.
    fn content(data: &IDataObject, index: i32, size: Option<u64>) -> Result<Option<Vec<u8>>> {
        if size.is_some_and(|size| size > MAX_FILE) {
            return Ok(None);
        }
        let by = TYMED(TYMED_ISTREAM.0 | TYMED_HGLOBAL.0);
        let medium = Medium::of(data, &format(named(CFSTR_FILECONTENTS), index, by))?;
        let mut content = match medium.stream() {
            Some(stream) => read(stream)?,
            None => medium.bytes()?.to_vec(),
        };
        // (Memory is given out in larger pieces.)
        if let Some(size) = size {
            content.truncate(size as usize);
        }
        Ok((content.len() as u64 <= MAX_FILE).then_some(content))
    }

    /// All of it, or a bit more than files may have.
    fn read(stream: &IStream) -> Result<Vec<u8>> {
        const PART: usize = 64 * 1024;
        // (Some were just written, and are at their end.)
        let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        let mut content = Vec::new();
        while content.len() as u64 <= MAX_FILE {
            let (at, mut read) = (content.len(), 0);
            content.resize(at + PART, 0);
            let to = content[at..].as_mut_ptr().cast();
            let result = unsafe { stream.Read(to, PART as u32, Some(&mut read)) };
            content.truncate(at + (read as usize).min(PART));
            result.ok()?;
            if read == 0 {
                break;
            }
        }
        Ok(content)
    }

    /// Data from another program, until it's given back.
    struct Medium(STGMEDIUM);

    impl Medium {
        fn of(data: &IDataObject, format: &FORMATETC) -> Result<Self> {
            Ok(Self(unsafe { data.GetData(format) }?))
        }

        fn global(&self) -> Result<windows::Win32::Foundation::HGLOBAL> {
            if self.0.tymed != TYMED_HGLOBAL.0 as u32 {
                bail!("it isn't in memory");
            }
            // SAFETY: that's what it is, then.
            Ok(unsafe { self.0.u.hGlobal })
        }

        fn stream(&self) -> Option<&IStream> {
            let is_stream = self.0.tymed == TYMED_ISTREAM.0 as u32;
            // SAFETY: that's what it is, then.
            is_stream.then(|| unsafe { self.0.u.pstm.as_ref() })?
        }

        /// What's in memory.
        fn bytes(&self) -> Result<Locked<'_>> {
            let global = self.global()?;
            let start = unsafe { GlobalLock(global) };
            if start.is_null() {
                return Err(windows::core::Error::from_thread().into());
            }
            // SAFETY: that's how long it is, and it's there as long as it's locked.
            let bytes = unsafe { slice::from_raw_parts(start.cast(), GlobalSize(global)) };
            Ok(Locked { global, bytes })
        }
    }

    impl Drop for Medium {
        fn drop(&mut self) {
            unsafe { ReleaseStgMedium(&mut self.0) };
        }
    }

    /// Memory that stays where it is.
    struct Locked<'a> {
        global: windows::Win32::Foundation::HGLOBAL,
        bytes: &'a [u8],
    }

    impl std::ops::Deref for Locked<'_> {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            self.bytes
        }
    }

    impl Drop for Locked<'_> {
        fn drop(&mut self) {
            // (It says so when nobody has it locked anymore, as an error.)
            let _ = unsafe { GlobalUnlock(self.global) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{cell::RefCell, fs, rc::Rc};
        use windows::{
            Win32::{
                Foundation::{DATA_S_SAMEFORMATETC, DV_E_FORMATETC, E_NOTIMPL, HGLOBAL},
                System::{
                    Com::{
                        IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM_0,
                    },
                    Memory::{GMEM_MOVEABLE, GlobalAlloc},
                },
                UI::Shell::SHCreateMemStream,
            },
            core::{BOOL, HRESULT},
        };

        /// How a program hands over what's in a file.
        #[derive(Clone, Copy)]
        enum By {
            Memory,
            Stream,
        }

        /// A file that another program holds: its name, how large it's said to be, what's in it,
        /// and how that's handed over (not at all, if it's a folder).
        type Held = (&'static str, Option<u64>, Vec<u8>, Option<By>);

        /// What's dragged, as another program has it: files on the disk, and those it holds.
        #[implement(IDataObject)]
        #[derive(Default)]
        struct Dragged {
            paths: Vec<PathBuf>,
            held: Vec<Held>,
        }

        fn memory(bytes: &[u8]) -> STGMEDIUM {
            let global: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.unwrap();
            unsafe {
                let to = GlobalLock(global).cast::<u8>();
                to.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
                let _ = GlobalUnlock(global);
            }
            STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: global },
                ..Default::default()
            }
        }

        fn utf16(text: &str) -> impl Iterator<Item = u8> {
            text.encode_utf16().chain([0]).flat_map(u16::to_ne_bytes)
        }

        impl Dragged {
            fn get(&self, format: &FORMATETC) -> Option<STGMEDIUM> {
                let kind = format.cfFormat;
                if kind == CF_HDROP.0 && !self.paths.is_empty() {
                    // Where the names start, where it's dropped, and that they're wide.
                    let head = [20u32, 0, 0, 0, 1];
                    let mut bytes: Vec<u8> = head.into_iter().flat_map(u32::to_ne_bytes).collect();
                    for path in &self.paths {
                        bytes.extend(utf16(path.to_str().unwrap()));
                    }
                    bytes.extend([0, 0]);
                    return Some(memory(&bytes));
                }
                if kind == named(CFSTR_FILEDESCRIPTORW) && !self.held.is_empty() {
                    let mut bytes = (self.held.len() as u32).to_ne_bytes().to_vec();
                    for (name, size, _, by) in &self.held {
                        let mut about = FILEDESCRIPTORW::default();
                        if let Some(size) = size {
                            about.dwFlags |= FD_FILESIZE.0 as u32;
                            about.nFileSizeHigh = (size >> 32) as u32;
                            about.nFileSizeLow = *size as u32;
                        }
                        if by.is_none() {
                            about.dwFlags |= FD_ATTRIBUTES.0 as u32;
                            about.dwFileAttributes = FILE_ATTRIBUTE_DIRECTORY.0;
                        }
                        let mut wide = [0; 260];
                        for (to, c) in wide.iter_mut().zip(name.encode_utf16()) {
                            *to = c;
                        }
                        about.cFileName = wide;
                        // SAFETY: it's plain numbers, without gaps.
                        let about: [u8; size_of::<FILEDESCRIPTORW>()] =
                            unsafe { std::mem::transmute(about) };
                        bytes.extend(about);
                    }
                    return Some(memory(&bytes));
                }
                if kind == named(CFSTR_FILECONTENTS) {
                    let (_, _, content, by) = self.held.get(format.lindex as usize)?;
                    return Some(match (*by)? {
                        By::Memory => memory(content),
                        By::Stream => {
                            let stream = unsafe { SHCreateMemStream(Some(content)) }?;
                            // As it is once it was written.
                            unsafe {
                                stream.Seek(0, windows::Win32::System::Com::STREAM_SEEK_END, None)
                            }
                            .unwrap();
                            STGMEDIUM {
                                tymed: TYMED_ISTREAM.0 as u32,
                                u: STGMEDIUM_0 {
                                    pstm: std::mem::ManuallyDrop::new(Some(stream)),
                                },
                                ..Default::default()
                            }
                        }
                    });
                }
                None
            }
        }

        impl IDataObject_Impl for Dragged_Impl {
            fn GetData(&self, format: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
                let format = unsafe { &*format };
                self.get(format).ok_or_else(|| DV_E_FORMATETC.into())
            }

            fn GetDataHere(
                &self,
                _: *const FORMATETC,
                _: *mut STGMEDIUM,
            ) -> windows::core::Result<()> {
                Err(E_NOTIMPL.into())
            }

            fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
                match self.get(unsafe { &*format }) {
                    Some(medium) => {
                        drop(Medium(medium));
                        S_OK
                    }
                    None => DV_E_FORMATETC,
                }
            }

            fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
                DATA_S_SAMEFORMATETC
            }

            fn SetData(
                &self,
                _: *const FORMATETC,
                _: *const STGMEDIUM,
                _: BOOL,
            ) -> windows::core::Result<()> {
                Err(E_NOTIMPL.into())
            }

            fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
                Err(E_NOTIMPL.into())
            }

            fn DAdvise(
                &self,
                _: *const FORMATETC,
                _: u32,
                _: Ref<IAdviseSink>,
            ) -> windows::core::Result<u32> {
                Err(E_NOTIMPL.into())
            }

            fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
                Err(E_NOTIMPL.into())
            }

            fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
                Err(E_NOTIMPL.into())
            }
        }

        /// Names, each with what's in the file or why that isn't known.
        type Files = Vec<(String, Result<Vec<u8>, String>)>;

        /// Drags that over a window which takes it if `takes`, and drops it there. Returns what
        /// that would do as it comes over the window and as it's dropped, what the app is told of
        /// drags, and what it gets.
        fn drop_on(
            dragged: Dragged,
            may: DROPEFFECT,
            takes: bool,
        ) -> ([DROPEFFECT; 2], String, Files) {
            let told = Rc::new(RefCell::new(String::new()));
            let got = Rc::new(RefCell::new(Files::new()));
            let (tell, gets) = (told.clone(), got.clone());
            let target: IDropTarget = Target {
                window: HWND::default(),
                helper: None,
                has_files: Cell::new(false),
                tell: Box::new(move |drag| {
                    let name = match drag {
                        Drag::Over => "over ",
                        Drag::Gone => "gone ",
                        Drag::Dropped(files) => {
                            *gets.borrow_mut() = files::read(files);
                            "dropped "
                        }
                    };
                    tell.borrow_mut().push_str(name);
                    takes
                }),
            }
            .into();
            let data: IDataObject = dragged.into();
            let (keys, at) = (MODIFIERKEYS_FLAGS(0), POINTL::default());
            let effects = unsafe {
                let mut enter = may;
                target.DragEnter(&data, keys, at, &mut enter).unwrap();
                let mut over = may;
                target.DragOver(keys, at, &mut over).unwrap();
                assert_eq!(over, enter);
                // Out of the window, and back.
                target.DragLeave().unwrap();
                let mut effect = may;
                target.DragEnter(&data, keys, at, &mut effect).unwrap();
                let mut dropped = may;
                target.Drop(&data, keys, at, &mut dropped).unwrap();
                [enter, dropped]
            };
            let told = told.borrow().clone();
            (effects, told, got.take())
        }

        const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | 2);

        #[test]
        fn files_on_the_disk_are_taken() {
            let folder = std::env::temp_dir().join(format!("koeyo drops {}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            let paths = [
                folder.join("cät.png"),
                folder.join("no such file"),
                folder.clone(),
            ];
            fs::write(&paths[0], b"a cat").unwrap();
            let dragged = Dragged {
                paths: paths.to_vec(),
                ..Default::default()
            };
            let (effects, told, files) = drop_on(dragged, ALL, true);
            fs::remove_dir_all(&folder).unwrap();
            assert_eq!(effects, [DROPEFFECT_COPY; 2]);
            assert_eq!(told, "over over gone over over gone dropped ");
            assert_eq!(files[0], ("cät.png".into(), Ok(b"a cat".to_vec())));
            assert!(
                files[1]
                    .1
                    .as_ref()
                    .unwrap_err()
                    .starts_with("no such file can't be read")
            );
            assert!(files[2].1.as_ref().unwrap_err().contains("is a folder"));
        }

        #[test]
        fn a_file_can_be_gone_once_it_was_dropped() {
            let path = std::env::temp_dir().join(format!("koeyo drop {}.png", std::process::id()));
            fs::write(&path, b"unpacked").unwrap();
            let opened = files::open(std::slice::from_ref(&path));
            fs::remove_file(&path).unwrap();
            assert_eq!(files::read(opened)[0].1, Ok(b"unpacked".to_vec()));
        }

        /// As Chrome's pictures are, and what's attached to mail.
        #[test]
        fn files_that_others_hold_are_taken() {
            let long = vec![7; 200_000];
            let dragged = Dragged {
                held: vec![
                    ("cat.webp", None, b"a cat!!!".repeat(4), Some(By::Memory)),
                    ("folder", None, Vec::new(), None),
                    (
                        "folder\\in it.txt",
                        Some(5),
                        b"12345678".to_vec(),
                        Some(By::Memory),
                    ),
                    ("long", None, long.clone(), Some(By::Stream)),
                    ("huge", Some(MAX_FILE + 1), Vec::new(), Some(By::Stream)),
                ],
                ..Default::default()
            };
            let (effects, _, files) = drop_on(dragged, ALL, true);
            assert_eq!(effects, [DROPEFFECT_COPY; 2]);
            let names: Vec<_> = files.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, ["cat.webp", "in it.txt", "long", "huge"]);
            assert_eq!(files[0].1, Ok(b"a cat!!!".repeat(4)));
            assert_eq!(files[1].1, Ok(b"12345".to_vec()));
            assert_eq!(files[2].1, Ok(long));
            assert_eq!(files[3].1, Err(too_large("huge")));
        }

        #[test]
        fn more_than_a_message_takes_is_told() {
            let one = ("a", None, vec![1; 16], Some(By::Memory));
            let dragged = Dragged {
                held: vec![one; MAX_FILES + 3],
                ..Default::default()
            };
            let (_, _, files) = drop_on(dragged, ALL, true);
            assert_eq!(files.len(), MAX_FILES + 1);
            assert_eq!(files[MAX_FILES].1, Err(files::too_many()));
            let paths = vec![PathBuf::from("no such file"); MAX_FILES + 3];
            let files = files::read(files::open(&paths));
            assert_eq!(files.len(), MAX_FILES + 1);
            assert_eq!(files[MAX_FILES].1, Err(files::too_many()));
        }

        #[test]
        fn text_is_not_taken() {
            let (effects, told, files) = drop_on(Dragged::default(), ALL, true);
            assert_eq!(effects, [DROPEFFECT_NONE; 2]);
            assert_eq!(told, "gone gone ");
            assert!(files.is_empty());
        }

        #[test]
        fn nothing_is_taken_without_a_chat() {
            let dragged = Dragged {
                held: vec![("a", None, vec![1], Some(By::Memory))],
                ..Default::default()
            };
            let (effects, told, files) = drop_on(dragged, ALL, false);
            assert_eq!(effects, [DROPEFFECT_NONE; 2]);
            assert!(!told.contains("dropped") && files.is_empty());
        }

        /// Whoever it's dragged from would delete what's moved.
        #[test]
        fn nothing_is_ever_moved() {
            let dragged = || Dragged {
                held: vec![("a", None, vec![1], Some(By::Memory))],
                ..Default::default()
            };
            let (effects, _, files) = drop_on(dragged(), DROPEFFECT(2), true);
            assert_eq!((effects, files.len()), ([DROPEFFECT_NONE; 2], 0));
            let (effects, _, files) = drop_on(dragged(), DROPEFFECT_LINK, true);
            assert_eq!((effects, files.len()), ([DROPEFFECT_LINK; 2], 1));
        }
    }
}
