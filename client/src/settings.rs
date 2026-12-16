//! What the client remembers between runs.

use crate::voice::Audio;
use anyhow::{Context, Result};
use koeyo_common::net::Fingerprint;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// How the user shares their screen, and watches others'.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenSettings {
    /// The most pictures per second, and megabits.
    pub fps: u32,
    pub mbps: u32,
    /// With the sound of what's shared.
    pub sound: bool,
    /// How loud what others share is, from 0 to 1.
    pub volume: f32,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        Self {
            fps: 60,
            mbps: 20,
            sound: true,
            volume: 1.0,
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// What was last logged in with.
    pub address: String,
    pub name: String,
    pub audio: Audio,
    pub screen: ScreenSettings,
    /// The servers the user trusts: the fingerprint each had, by address.
    servers: BTreeMap<String, String>,
}

/// Where they're kept; `None` if the system has no place for settings.
pub fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("koeyo").join("client.toml"))
}

impl Settings {
    /// The settings at `path`. If they can't be read, the file is set aside: it isn't
    /// overwritten, and its servers have to be trusted anew.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("can't read {}", path.display())),
        };
        toml::from_str(&text).or_else(|e| {
            let aside = path.with_extension("toml.broken");
            fs::rename(path, &aside)?;
            Err(e).with_context(|| format!("the settings are broken; see {}", aside.display()))
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        // So there's always a whole file.
        let new = path.with_extension("toml.new");
        fs::write(&new, toml::to_string(self)?)?;
        fs::rename(&new, path)?;
        Ok(())
    }

    /// The fingerprint that the server at `address` has to have, if it's known. One that
    /// can't be read is an error: it was there for a reason.
    pub fn server(&self, address: &str) -> Result<Option<Fingerprint>> {
        let Some(fingerprint) = self.servers.get(&key(address)) else {
            return Ok(None);
        };
        let fingerprint = fingerprint.parse().with_context(|| {
            format!("the settings have a broken fingerprint for {address}: {fingerprint:?}")
        })?;
        Ok(Some(fingerprint))
    }

    pub fn trust(&mut self, address: &str, fingerprint: Fingerprint) {
        self.servers.insert(key(address), fingerprint.to_string());
    }
}

fn key(address: &str) -> String {
    address.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::net::Identity;

    fn file(name: &str) -> PathBuf {
        let folder = format!("koeyo-settings-{}-{name}", std::process::id());
        std::env::temp_dir().join(folder).join("client.toml")
    }

    #[test]
    fn settings_are_kept() {
        let path = file("kept");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        let fingerprint = Identity::generate().unwrap().fingerprint();
        let mut settings = Settings {
            address: "Example.com:1".into(),
            name: "zoë".into(),
            ..Default::default()
        };
        settings.trust("Example.com:1", fingerprint);
        settings.save(&path).unwrap();
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.server(" example.COM:1").unwrap(), Some(fingerprint));
        assert_eq!(loaded.server("example.com").unwrap(), None);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn broken_settings_are_set_aside() {
        let path = file("broken");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "name = ").unwrap();
        assert!(Settings::load(&path).is_err());
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        let aside = path.with_extension("toml.broken");
        assert_eq!(fs::read_to_string(aside).unwrap(), "name = ");

        let text = "[servers]\n\"example.com\" = \"abc\"\n";
        let settings: Settings = toml::from_str(text).unwrap();
        assert!(settings.server("example.com").is_err());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
