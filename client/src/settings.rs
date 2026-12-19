//! What the client remembers between runs.

use crate::voice::Audio;
use anyhow::{Context, Result};
use koeyo_common::{
    net::Fingerprint,
    proto::{Token, UserId},
};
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
    /// In game mode (see `koeyo_screen::share::Settings::game`).
    pub game: bool,
    /// How loud what others share is, from 0 to 1.
    pub volume: f32,
    /// How wide the chat is beside that, and which share of the height it has below it.
    pub chat_width: f32,
    pub chat_share: f32,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        Self {
            fps: 60,
            mbps: 20,
            sound: true,
            game: false,
            volume: 1.0,
            chat_width: 340.0,
            chat_share: 0.45,
        }
    }
}

/// The loudest that someone can be, in percent.
pub const LOUDEST: u32 = 200;

/// How someone sounds to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Person {
    /// In percent, up to [`LOUDEST`].
    pub volume: u32,
    pub muted: bool,
}

impl Default for Person {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
        }
    }
}

/// How loud bots are until the user says otherwise: music is louder than voices.
pub const BOT_VOLUME: u32 = 25;

impl Person {
    /// What to multiply their voice with.
    pub fn level(self) -> f32 {
        if self.muted {
            return 0.0;
        }
        let volume = self.volume.min(LOUDEST) as f32 / 100.0;
        // Half of it sounds half as loud like this.
        if volume < 1.0 {
            volume * volume
        } else {
            volume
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
    /// How the app looks (see [`crate::theme`]).
    pub theme: String,
    /// What logs the user in again on each server, as long as they don't log out: protected so
    /// only they can read it, on this computer.
    tokens: BTreeMap<String, String>,
    /// The servers the user trusts: the fingerprint each had, by address.
    servers: BTreeMap<String, String>,
    /// Those who don't sound as they come, by the server's fingerprint and their number there.
    people: BTreeMap<String, BTreeMap<String, Person>>,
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

    /// What logs the user in again at `address`, if they didn't log out.
    pub fn token(&self, address: &str) -> Option<Token> {
        let kept = self.tokens.get(&key(address))?;
        crate::secret::reveal(kept).map(Token)
    }

    pub fn keep_token(&mut self, address: &str, token: &Token) {
        match crate::secret::hide(&token.0) {
            Some(hidden) => self.tokens.insert(key(address), hidden),
            None => self.tokens.remove(&key(address)),
        };
    }

    pub fn forget_token(&mut self, address: &str) {
        self.tokens.remove(&key(address));
    }

    /// How someone on a server sounds.
    pub fn person(&self, server: &str, who: UserId, bot: bool) -> Person {
        let people = self.people.get(server);
        let person = people.and_then(|people| people.get(&who.0.to_string()));
        person.copied().unwrap_or_else(|| usual(bot))
    }

    pub fn set_person(&mut self, server: &str, who: UserId, bot: bool, person: Person) {
        let people = self.people.entry(server.to_owned()).or_default();
        match person == usual(bot) {
            true => people.remove(&who.0.to_string()),
            false => people.insert(who.0.to_string(), person),
        };
    }

    /// All on a server who don't sound as they come.
    pub fn people(&self, server: &str) -> Vec<(UserId, Person)> {
        let people = self.people.get(server).into_iter().flatten();
        let person = |(who, person): (&String, &Person)| Some((UserId(who.parse().ok()?), *person));
        people.filter_map(person).collect()
    }
}

/// How someone sounds until the user changes it.
fn usual(bot: bool) -> Person {
    match bot {
        true => Person {
            volume: BOT_VOLUME,
            muted: false,
        },
        false => Person::default(),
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
    fn people_stay_as_loud_as_they_were_made() {
        let (zoe, max, bot) = (UserId(7), UserId(8), UserId(9));
        let loud = |volume, muted| Person { volume, muted };
        let mut settings = Settings::default();
        settings.set_person("a", zoe, false, loud(150, false));
        settings.set_person("a", max, false, loud(50, true));
        let text = toml::to_string(&settings).unwrap();
        let mut settings: Settings = toml::from_str(&text).unwrap();
        assert_eq!(settings.person("a", zoe, false).level(), 1.5);
        assert_eq!(settings.person("a", max, false).level(), 0.0);
        assert_eq!(settings.person("b", zoe, false).level(), 1.0);
        settings.set_person("a", max, false, loud(100, false));
        assert_eq!(settings.people("a"), [(zoe, loud(150, false))]);
        // Bots are quieter, until they're made louder.
        assert_eq!(settings.person("a", bot, true), loud(BOT_VOLUME, false));
        settings.set_person("a", bot, true, loud(100, false));
        assert_eq!(settings.person("a", bot, true), loud(100, false));
        settings.set_person("a", bot, true, loud(BOT_VOLUME, false));
        assert_eq!(settings.people("a"), [(zoe, loud(150, false))]);
        assert_eq!(loud(50, false).level(), 0.25);
        assert_eq!(loud(9999, false).level(), 2.0);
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
