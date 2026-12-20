//! What only the user may read: protected by Windows for their account on this computer.
//! Elsewhere it's as it is, and the file that it's kept in is the user's alone to read (see
//! `settings.rs`).

/// \`text\`, protected, as hex. \`None\` if that doesn't work.
pub fn hide(text: &str) -> Option<String> {
    let hidden = imp::protect(text.as_bytes())?;
    Some(hidden.iter().map(|b| format!("{b:02x}")).collect())
}

/// What [\`hide\`] protected, if this user can read it here.
pub fn reveal(hidden: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = (0..hidden.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hidden.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(imp::unprotect(&bytes?)?).ok()
}

#[cfg(windows)]
mod imp {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let input = blob(data);
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: the blobs point at what lives until the call returns, and Windows allocates
        // the output, which is copied and then freed.
        unsafe {
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .ok()?;
            Some(take(output))
        }
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let input = blob(data);
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in protect.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .ok()?;
            Some(take(output))
        }
    }

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr().cast_mut(),
        }
    }

    /// SAFETY: \`blob\` has to be what Windows allocated, and not used after.
    unsafe fn take(blob: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: Windows wrote that many bytes there.
        let bytes = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize) };
        let owned = bytes.to_vec();
        // SAFETY: it was allocated with LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(blob.pbData.cast()))) };
        owned
    }
}

/// As it is.
#[cfg(not(windows))]
mod imp {
    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        Some(data.to_vec())
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        Some(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_hidden_is_revealed() {
        let hidden = hide("abc123").unwrap();
        assert!(!hidden.contains("abc123"));
        assert_eq!(reveal(&hidden).as_deref(), Some("abc123"));
        assert_eq!(reveal("zz"), None);
        // What Windows protected is no longer anything when it's cut short.
        #[cfg(windows)]
        assert_eq!(reveal(&hidden[2..]), None);
    }
}
