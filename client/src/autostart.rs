//! Opening koeyo when the computer starts, once the user has logged in to it: that's written where
//! the system keeps which programs to open then, and nowhere else, so what the settings show is how
//! it is.

use anyhow::{Context, Result};
use std::path::PathBuf;

pub use imp::{is_on, is_possible};

/// What koeyo is started with then.
pub const AT_START: &str = "--at-start";

/// Whether this koeyo was opened because the computer started.
pub fn is_now() -> bool {
    std::env::args_os().any(|arg| arg == AT_START)
}

/// Has koeyo open when the computer starts, or not anymore.
pub fn set(on: bool) -> Result<()> {
    match on {
        true => imp::turn_on(&program()?),
        false => imp::turn_off(),
    }
}

/// What to start: this program, or the AppImage that it's from.
fn program() -> Result<PathBuf> {
    #[cfg(not(windows))]
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Ok(appimage.into());
    }
    std::env::current_exe().context("koeyo doesn't know where it is")
}

/// Windows has a list of what to start in the registry, for each user. What they turned off in
/// Windows' own settings (or in the Task Manager) stays there, and is noted in another list.
#[cfg(windows)]
mod imp {
    use super::AT_START;
    use anyhow::{Context, Result};
    use std::path::Path;
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR},
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
        },
        core::HSTRING,
    };

    /// What koeyo is called in both lists. (The uninstaller removes it from them.)
    const NAME: &str = "koeyo";

    const LISTS: Lists = Lists {
        run: r"Software\Microsoft\Windows\CurrentVersion\Run",
        approved: r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
    };

    /// Where the lists are.
    struct Lists<'a> {
        run: &'a str,
        approved: &'a str,
    }

    pub fn is_possible() -> bool {
        true
    }

    pub fn is_on() -> bool {
        LISTS.is_on()
    }

    pub fn turn_on(program: &Path) -> Result<()> {
        LISTS.turn_on(program)
    }

    pub fn turn_off() -> Result<()> {
        LISTS.turn_off()
    }

    impl Lists<'_> {
        fn is_on(&self) -> bool {
            // (Its first byte is even while the program may start.)
            let turned_off =
                read(self.approved).is_some_and(|v| v.first().is_some_and(|b| b % 2 == 1));
            read(self.run).is_some() && !turned_off
        }

        fn turn_on(&self, program: &Path) -> Result<()> {
            let command = format!("\"{}\" {AT_START}", program.display());
            let value: Vec<u16> = command.encode_utf16().chain([0]).collect();
            // SAFETY: it reads what's in the vector, of the size given.
            let written = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(self.run),
                    &HSTRING::from(NAME),
                    REG_SZ.0,
                    Some(value.as_ptr().cast()),
                    size_of_val(&value[..]) as u32,
                )
            };
            written.ok().context("Windows doesn't take it")?;
            remove(self.approved)
        }

        fn turn_off(&self) -> Result<()> {
            remove(self.run)?;
            remove(self.approved)
        }
    }

    /// What a list has for koeyo, if anything.
    fn read(list: &str) -> Option<Vec<u8>> {
        let (list, name) = (HSTRING::from(list), HSTRING::from(NAME));
        let mut size = 0;
        let get = |to: Option<*mut _>, size: &mut u32| {
            // SAFETY: there's room for `size` bytes, if there's any for them to go to.
            unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &list,
                    &name,
                    RRF_RT_ANY,
                    None,
                    to,
                    Some(size),
                )
            }
        };
        if get(None, &mut size) != ERROR_SUCCESS {
            return None;
        }
        let mut value = vec![0; size as usize];
        let read = get(Some(value.as_mut_ptr().cast()), &mut size);
        value.truncate(size as usize);
        (read == ERROR_SUCCESS).then_some(value)
    }

    /// Takes koeyo off a list, if it's there.
    fn remove(list: &str) -> Result<()> {
        // SAFETY: both texts live through the call.
        let removed: WIN32_ERROR = unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(list),
                &HSTRING::from(NAME),
            )
        };
        match removed {
            ERROR_FILE_NOT_FOUND => Ok(()),
            other => other.ok().context("Windows doesn't take it"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Registry::{REG_BINARY, RegDeleteTreeW};

        #[test]
        fn windows_is_told_what_to_start() {
            // (Not in its own lists.)
            let place = format!(r"Software\koeyo-test-{}", std::process::id());
            let (run, approved) = (format!(r"{place}\Run"), format!(r"{place}\Approved"));
            let lists = Lists {
                run: &run,
                approved: &approved,
            };
            assert!(!lists.is_on());
            lists.turn_off().unwrap();
            lists.turn_on(Path::new(r"C:\a folder\koeyo.exe")).unwrap();
            assert!(lists.is_on());
            let kept = read(&run).unwrap();
            let (twos, _) = kept.as_chunks();
            let kept: Vec<u16> = twos.iter().map(|two| u16::from_le_bytes(*two)).collect();
            let kept = String::from_utf16(&kept).unwrap();
            assert_eq!(kept, "\"C:\\a folder\\koeyo.exe\" --at-start\0");
            // Turned off in Windows' settings, it's off here too, until it's turned on here.
            let set = |first: u8| {
                let value = [first, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
                let set = unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        &HSTRING::from(&approved),
                        &HSTRING::from(NAME),
                        REG_BINARY.0,
                        Some(value.as_ptr().cast()),
                        value.len() as u32,
                    )
                };
                set.ok().unwrap();
            };
            set(3);
            assert!(!lists.is_on());
            set(2);
            assert!(lists.is_on());
            set(3);
            lists.turn_on(Path::new("koeyo.exe")).unwrap();
            assert!(lists.is_on());
            lists.turn_off().unwrap();
            assert!(!lists.is_on() && read(&run).is_none());
            let removed = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&place)) };
            removed.ok().unwrap();
        }
    }
}

/// Linux' desktops open what has a file in a folder of the user's settings.
#[cfg(not(windows))]
mod imp {
    use super::{AT_START, entry};
    use crate::APP_ID;
    use anyhow::{Context, Result, ensure};
    use koeyo_screen::portal;
    use std::{
        fs, io,
        path::{Path, PathBuf},
    };

    fn file() -> Option<PathBuf> {
        let folder = dirs::config_dir()?.join("autostart");
        Some(folder.join(format!("{APP_ID}.desktop")))
    }

    /// A Flatpak doesn't get to that folder, but to one of its own that nobody looks in. So the
    /// desktop is asked to do it. As it doesn't tell how it is, the file is in that other folder
    /// as well.
    fn is_sandboxed() -> bool {
        std::env::var_os("FLATPAK_ID").is_some()
    }

    pub fn is_possible() -> bool {
        file().is_some()
    }

    pub fn is_on() -> bool {
        is_possible() && file().is_some_and(|file| file.exists())
    }

    pub fn turn_on(program: &Path) -> Result<()> {
        let file = file().context("there's no folder for settings")?;
        if is_sandboxed() {
            let name = program.file_name().and_then(|name| name.to_str());
            let command = [name.unwrap_or("koeyo"), AT_START];
            ensure!(
                portal::open_at_start(Some(&command))?,
                "the desktop doesn't allow it"
            );
        }
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(&file, entry(program, APP_ID))
            .with_context(|| format!("can't write {}", file.display()))
    }

    pub fn turn_off() -> Result<()> {
        let file = file().context("there's no folder for settings")?;
        if is_sandboxed() {
            portal::open_at_start(None)?;
        }
        match fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("can't remove {}", file.display()))
            }
            _ => Ok(()),
        }
    }
}

/// What the file says that has Linux' desktops open koeyo.
#[cfg(any(test, not(windows)))]
fn entry(program: &std::path::Path, id: &str) -> String {
    // These mean something in there, even between quotes; and so does what's put before them, as
    // it does in any text of the file.
    let mut quoted = String::new();
    for c in program.display().to_string().chars() {
        match c {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => quoted.extend([r"\\", c.encode_utf8(&mut [0; 4])]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=koeyo\nExec=\"{quoted}\" {AT_START}\nIcon={id}\nTerminal=false\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn linux_is_told_what_to_start() {
        let line = |program: &str| {
            let entry = entry(Path::new(program), "koeyo.id");
            assert!(entry.starts_with("[Desktop Entry]\n") && entry.contains("\nIcon=koeyo.id\n"));
            let line = entry.lines().find_map(|line| line.strip_prefix("Exec="));
            line.unwrap().to_owned()
        };
        assert_eq!(
            line("/home/zoe/my apps/koeyo.AppImage"),
            "\"/home/zoe/my apps/koeyo.AppImage\" --at-start"
        );
        assert_eq!(
            line(r#"/100%/$a"b\c"#),
            r#""/100%%/\\$a\\"b\\\\c" --at-start"#
        );
    }
}
