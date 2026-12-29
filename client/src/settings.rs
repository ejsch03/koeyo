//! What the client remembers between runs.

#[cfg(target_arch = "wasm32")]
pub use crate::web::kept::path;
#[cfg(target_arch = "wasm32")]
use crate::web::kept::{read, set_aside, write};
use crate::{
    voice::Audio,
    zoom::{LARGEST, SMALLEST},
};
use anyhow::{Context, Result};
use koeyo_common::{
    net::Fingerprint,
    proto::{ChannelId, Token, UserId},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};
#[cfg(not(target_arch = "wasm32"))]
use std::{fs, io, path::PathBuf};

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
    /// How loud videos are that were sent.
    pub film_volume: f32,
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
            film_volume: 1.0,
            chat_width: 340.0,
            chat_share: 0.45,
        }
    }
}

/// The loudest that someone can be, and chimes, in percent.
pub const LOUDEST: u32 = 200;

/// What to multiply a sound with that's to be this loud, in percent.
pub fn level(percent: u32) -> f32 {
    let volume = percent.min(LOUDEST) as f32 / 100.0;
    // Half of it sounds half as loud like this.
    if volume < 1.0 {
        volume * volume
    } else {
        volume
    }
}

/// What the user chose in the settings that isn't about anything else here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// How loud chimes are, in percent, up to [`LOUDEST`]. There are none at 0.
    pub chimes: u32,
    /// Times are from 0:00 to 23:59, rather than AM and PM.
    pub long_clock: bool,
    /// GIFs only move while the mouse is on them.
    pub still: bool,
    /// Messages that name the user pop up (see [`crate::popup`])...
    pub popups: bool,
    /// ...and are heard.
    pub call_chime: bool,
    /// Opened because the computer started (see [`crate::autostart`]), koeyo is hidden at first.
    pub starts_hidden: bool,
    /// Closing the window only hides it.
    pub stays: bool,
    /// Minimizing it hides it, too.
    pub minimizes: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            chimes: 100,
            long_clock: false,
            still: false,
            popups: true,
            call_chime: true,
            starts_hidden: true,
            stays: true,
            minimizes: false,
        }
    }
}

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
        match self.muted {
            true => 0.0,
            false => level(self.volume),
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
    pub preferences: Preferences,
    /// How the app looks (see [`crate::theme`]).
    pub theme: String,
    /// How large everything is, in percent, unless it's as it comes (see [`crate::zoom`]).
    scale: Option<u32>,
    /// What logs the user in again on each server, as long as they don't log out: protected so
    /// only they can read it, on this computer.
    tokens: BTreeMap<String, String>,
    /// The servers the user trusts: the fingerprint each had, by address.
    servers: BTreeMap<String, String>,
    /// Those who don't sound as they come, by the server's fingerprint and their number there.
    people: BTreeMap<String, BTreeMap<String, Person>>,
    /// What the user calls others, by the same.
    nicknames: BTreeMap<String, BTreeMap<String, String>>,
    /// The channels that the user doesn't care for, by the server's fingerprint.
    muted: BTreeMap<String, BTreeSet<i64>>,
    /// How strong the colors of themes are, in percent, unless they are as they come.
    intensity: BTreeMap<String, u32>,
    /// How often the user reacted with which emoji.
    reactions: BTreeMap<String, u32>,
}

/// The longest nickname, in characters.
pub const MAX_NICKNAME: usize = 32;

/// How strong a theme's colors can be, in percent.
pub const STRONGEST: u32 = 200;

/// What's offered to react with, until the user has favorites.
const USUAL_REACTIONS: [&str; 8] = ["👍", "❤️", "😂", "😮", "😢", "🔥", "🎉", "👀"];

/// What's kept there, if anything is.
#[cfg(not(target_arch = "wasm32"))]
fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts what's kept there somewhere else, for whoever wants to see what was wrong with it.
#[cfg(not(target_arch = "wasm32"))]
fn set_aside(path: &Path, aside: &Path) -> io::Result<()> {
    fs::rename(path, aside)
}

/// Keeps that there, whole or not at all.
#[cfg(not(target_arch = "wasm32"))]
fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("toml.new");
    write_own(&new, text)?;
    fs::rename(&new, path)
}

/// Writes a file that only the user may read: outside of Windows, nothing else protects the
/// token in it (see [`crate::secret`]).
#[cfg(not(target_arch = "wasm32"))]
fn write_own(path: &Path, text: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::PermissionsExt};
        let mut file = fs::File::create(path)?;
        // (Also if it was there, made otherwise.)
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())
    }
    #[cfg(not(unix))]
    fs::write(path, text)
}

/// Where they're kept; `None` if the system has no place for settings.
#[cfg(not(target_arch = "wasm32"))]
pub fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("koeyo").join("client.toml"))
}

impl Settings {
    /// The settings at `path`. If they can't be read, the file is set aside: it isn't
    /// overwritten, and its servers have to be trusted anew.
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path).with_context(|| format!("can't read {}", path.display()))?;
        let Some(text) = text else {
            return Ok(Self::default());
        };
        toml::from_str(&text).or_else(|e| {
            let aside = path.with_extension("toml.broken");
            set_aside(path, &aside)?;
            Err(e).with_context(|| format!("the settings are broken; see {}", aside.display()))
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write(path, &toml::to_string(self)?)?;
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

impl Settings {
    /// What the user calls others on a server.
    pub fn nicknames(&self, server: &str) -> HashMap<UserId, String> {
        let names = self.nicknames.get(server).into_iter().flatten();
        names
            .filter_map(|(who, name)| Some((UserId(who.parse().ok()?), name.clone())))
            .collect()
    }

    /// Calls someone so from now on, or not anymore if there's nothing to it.
    pub fn set_nickname(&mut self, server: &str, who: UserId, typed: &str) {
        let name: String = typed.chars().filter(|c| !c.is_control()).collect();
        let name: String = name.trim().chars().take(MAX_NICKNAME).collect();
        let names = self.nicknames.entry(server.to_owned()).or_default();
        match name.is_empty() {
            true => names.remove(&who.0.to_string()),
            false => names.insert(who.0.to_string(), name),
        };
    }

    pub fn muted(&self, server: &str) -> HashSet<ChannelId> {
        self.muted
            .get(server)
            .into_iter()
            .flatten()
            .copied()
            .map(ChannelId)
            .collect()
    }

    /// Mutes a channel, or not anymore.
    pub fn toggle_muted(&mut self, server: &str, channel: ChannelId) {
        let muted = self.muted.entry(server.to_owned()).or_default();
        if !muted.remove(&channel.0) {
            muted.insert(channel.0);
        }
    }

    /// How strong a theme's colors are, in percent.
    pub fn intensity(&self, theme: &str) -> u32 {
        self.intensity
            .get(theme)
            .map_or(100, |percent| (*percent).min(STRONGEST))
    }

    pub fn set_intensity(&mut self, theme: &str, percent: u32) {
        match percent {
            100 => self.intensity.remove(theme),
            _ => self
                .intensity
                .insert(theme.to_owned(), percent.min(STRONGEST)),
        };
    }

    /// How large everything is, in percent.
    pub fn scale(&self) -> u32 {
        self.scale
            .map_or(100, |percent| percent.clamp(SMALLEST, LARGEST))
    }

    pub fn set_scale(&mut self, percent: u32) {
        self.scale = (percent != 100).then_some(percent);
    }

    /// The user reacted with that.
    pub fn reacted(&mut self, emoji: &str) {
        let times = self.reactions.entry(emoji.to_owned()).or_default();
        *times = times.saturating_add(1);
    }

    /// What the user reacts with most, then what's usual.
    pub fn favorites(&self) -> Vec<String> {
        let mut used: Vec<(&String, &u32)> = self.reactions.iter().collect();
        let usual = |emoji: &str| {
            USUAL_REACTIONS
                .iter()
                .position(|usual| *usual == emoji)
                .unwrap_or(usize::MAX)
        };
        used.sort_by_key(|(emoji, times)| (std::cmp::Reverse(**times), usual(emoji)));
        let mut favorites: Vec<String> = used.into_iter().map(|(emoji, _)| emoji.clone()).collect();
        for emoji in USUAL_REACTIONS {
            if !favorites.iter().any(|favorite| favorite == emoji) {
                favorites.push(emoji.into());
            }
        }
        favorites.truncate(USUAL_REACTIONS.len());
        favorites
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

    #[test]
    fn what_the_user_calls_others_is_kept() {
        let mut settings = Settings::default();
        settings.set_nickname("a", UserId(2), "  Kai\tju ");
        settings.set_nickname("a", UserId(3), &"x".repeat(50));
        settings.set_nickname("b", UserId(2), "else");
        let kept: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            kept.nicknames("a"),
            HashMap::from([
                (UserId(2), "Kaiju".into()),
                (UserId(3), "x".repeat(MAX_NICKNAME))
            ])
        );
        settings.set_nickname("a", UserId(2), " ");
        assert_eq!(settings.nicknames("a").len(), 1);
        assert_eq!(settings.nicknames("c").len(), 0);
    }

    #[test]
    fn channels_are_muted_on_one_server() {
        let mut settings = Settings::default();
        settings.toggle_muted("a", ChannelId(1));
        settings.toggle_muted("a", ChannelId(2));
        settings.toggle_muted("a", ChannelId(1));
        assert_eq!(settings.muted("a"), HashSet::from([ChannelId(2)]));
        assert!(settings.muted("b").is_empty());
    }

    #[test]
    fn the_most_used_reactions_come_first() {
        let mut settings = Settings::default();
        assert_eq!(settings.favorites(), USUAL_REACTIONS);
        for emoji in ["🐸", "🎉", "🐸", "👀"] {
            settings.reacted(emoji);
        }
        assert_eq!(settings.favorites()[..5], ["🐸", "🎉", "👀", "👍", "❤️"]);
        assert_eq!(settings.favorites().len(), USUAL_REACTIONS.len());
    }

    #[test]
    fn each_theme_is_as_strong_as_it_was_set() {
        let mut settings = Settings::default();
        settings.set_intensity("nord", 150);
        settings.set_intensity("vesper", 999);
        let strong = ["nord", "vesper", "koeyo"].map(|theme| settings.intensity(theme));
        assert_eq!(strong, [150, STRONGEST, 100]);
        settings.set_intensity("nord", 100);
        assert_eq!(settings.intensity("nord"), 100);
    }

    #[test]
    fn everything_stays_as_large_as_it_was_made() {
        let mut settings = Settings::default();
        assert_eq!(settings.scale(), 100);
        settings.set_scale(130);
        let kept: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(kept.scale(), 130);
        settings.set_scale(100);
        assert_eq!(settings, Settings::default());
        // Whatever someone writes there, the window can be used.
        for (text, percent) in [("scale = 0", SMALLEST), ("scale = 9999", LARGEST)] {
            assert_eq!(toml::from_str::<Settings>(text).unwrap().scale(), percent);
        }
    }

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
