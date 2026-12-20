//! Songs from Spotify, by way of librespot, as a user with Premium: what kun-bot does.

use super::{
    Covers, Finding, Found, Library, Looking, Song, Sorry,
    links::{Query, parse_query},
    musiclink::MusicLink,
    setup::{self, Account},
    tape::{Sample, Tape},
    web::Web,
};
use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, stream};
use koeyo_common::proto::{Music, MusicSetup, PictureId};
use librespot_core::{FileId, Session, SessionConfig, SpotifyId, SpotifyUri, cache::Cache};
use librespot_metadata::{Album, Metadata, Playlist, Track};
use librespot_playback::{
    audio_backend::{Sink, SinkResult},
    config::{Bitrate, PlayerConfig},
    convert::Converter,
    decoder::AudioPacket,
    mixer::NoOpVolume,
    player::{Player, PlayerEvent},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, watch},
    time::timeout,
};

/// The most songs that one album or playlist adds.
const MOST_SONGS: usize = 500;

/// How many songs' details are asked for at once.
const AT_ONCE: usize = 16;

/// How long it may take to connect.
pub(super) const CONNECT_FOR: Duration = Duration::from_secs(30);

/// Songs in a row that loaded nothing, before the session is taken for broken. It may say it's
/// fine for a minute and more after it stopped working.
const MOST_DRY: u32 = 2;

/// What users are told when Spotify doesn't answer.
const NO_ANSWER: &str = "Spotify doesn't answer. Try again in a minute.";

/// And as long as there's no account to play it with.
const NO_ACCOUNT: &str =
    "I'm not connected to Spotify. An admin of this server can do that: click on me.";

#[derive(Clone)]
pub struct Spotify(pub(super) Arc<Inner>);

pub(super) struct Inner {
    /// Where the account and the app are kept.
    pub folder: PathBuf,
    pub cache: Cache,
    pub session: Mutex<Option<Session>>,
    pub dry: AtomicU32,
    musiclink: Option<MusicLink>,
    pub account: RwLock<Account>,
    /// For searching for more than songs, if there's an app.
    pub web: RwLock<Option<Arc<Web>>>,
    /// What of it there is, for whoever wants to know when that changes.
    pub has: watch::Sender<MusicSetup>,
    /// The server itself, which tries accounts in a process of its own. Without it, that's done
    /// here, where an account without Premium ends everything.
    pub program: Option<PathBuf>,
    /// Held while an admin changes that.
    pub changing: Mutex<()>,
}

impl Spotify {
    /// Logs in with the credentials that librespot keeps in `folder` (`credentials.json`), once
    /// it's needed. An admin gives them if there are none (see [`super::setup`]). Links from other
    /// services are converted with a MusicLink key, if there's one. The music channel searches with
    /// a Spotify app's id and secret, from `app.json` there.
    /// Accounts are tried by `program`, which is the server (see [`super::setup::TRY`]).
    pub fn new(
        folder: &Path,
        musiclink_key: Option<String>,
        program: Option<PathBuf>,
    ) -> Result<Self> {
        choose_cryptography();
        let cache = Cache::new(Some(folder), None, None, None)?;
        let account = match cache.credentials() {
            Some(_) => Account::Untried,
            None => Account::Missing,
        };
        let musiclink = musiclink_key.map(MusicLink::new).transpose()?;
        let app = folder.join("app.json");
        let web = match app.exists() {
            true => Some(
                Web::from_file(&app).with_context(|| format!("can't read {}", app.display()))?,
            ),
            false => None,
        };
        let spotify = Self(Arc::new(Inner {
            folder: folder.to_owned(),
            cache,
            session: Mutex::default(),
            dry: AtomicU32::new(0),
            musiclink,
            account: RwLock::new(account),
            web: RwLock::new(web.map(Arc::new)),
            has: watch::Sender::default(),
            program,
            changing: Mutex::default(),
        }));
        spotify.look();
        Ok(spotify)
    }

    fn web(&self) -> Option<Arc<Web>> {
        self.0.web.read().unwrap().clone()
    }

    /// A session that works, as far as anyone can tell.
    pub async fn session(&self) -> Result<Session> {
        let mut session = self.0.session.lock().await;
        let dry = self.0.dry.load(Ordering::Relaxed) >= MOST_DRY;
        if let Some(working) = session.as_ref().filter(|s| !s.is_invalid() && !dry) {
            return Ok(working.clone());
        }
        if let Some(broken) = session.take() {
            tracing::warn!("connecting to Spotify again");
            // What waits for it then fails, instead of waiting forever.
            broken.shutdown();
        }
        let account = *self.0.account.read().unwrap();
        match account {
            Account::Works => {}
            Account::Untried => match self.try_account(&self.0.folder, None).await {
                Ok(()) => self.set_account(Account::Works),
                Err(setup::Failed::Refused(why)) => {
                    self.set_account(Account::Refused);
                    bail!("the account can't be used: {why}");
                }
                Err(setup::Failed::Unknown(why)) => bail!(why),
            },
            Account::Missing | Account::Refused => bail!("there's no account"),
        }
        // Those it gave last time, which are good for longer than those it started with.
        let credentials = self
            .0
            .cache
            .credentials()
            .context("the credentials are gone")?;
        let new = Session::new(SessionConfig::default(), Some(self.0.cache.clone()));
        let connected = timeout(CONNECT_FOR, new.connect(credentials, true)).await;
        connected.context("connecting took too long")??;
        self.0.dry.store(0, Ordering::Relaxed);
        Ok(session.insert(new).clone())
    }

    async fn working(&self) -> Result<Session, Sorry> {
        self.session().await.map_err(|e| {
            if !self.has().account {
                return Sorry(NO_ACCOUNT.into());
            }
            tracing::error!("can't connect to Spotify: {e:#}");
            Sorry(NO_ANSWER.into())
        })
    }

    async fn find(&self, what: &str) -> Result<Found, Sorry> {
        match parse_query(what)? {
            Query::Uri(uri) => self.resolve(uri).await,
            // Playlists are the only thing that anyone pastes an id for.
            Query::BareId(id) => match self.playlist(None, id).await {
                Ok(found) => Ok(found),
                Err(_) => self.resolve(SpotifyUri::Track { id }).await,
            },
            Query::Elsewhere(link) => {
                let Some(musiclink) = &self.0.musiclink else {
                    return Err(Sorry("I can only take links from Spotify.".into()));
                };
                let converted = musiclink.to_spotify(&link).await?;
                match parse_query(&converted)? {
                    Query::Uri(uri) => self.resolve(uri).await,
                    _ => Err(Sorry("The link converter said something odd.".into())),
                }
            }
            Query::Text => self.search(what).await,
        }
    }

    async fn resolve(&self, uri: SpotifyUri) -> Result<Found, Sorry> {
        match uri {
            SpotifyUri::Track { .. } => {
                let song = self.songs(vec![uri]).await?.pop();
                let song = song.ok_or_else(|| Sorry("I can't find that song.".into()))?;
                Ok(Found {
                    songs: vec![song],
                    title: None,
                })
            }
            SpotifyUri::Album { .. } => {
                let session = self.working().await?;
                let album = Album::get(&session, &uri).await.map_err(|e| {
                    tracing::info!("no album {uri}: {e}");
                    Sorry("I can't find that album.".into())
                })?;
                let songs = album.tracks().cloned().collect();
                self.collection(album.name.clone(), songs).await
            }
            SpotifyUri::Playlist { user, id } => self.playlist(user, id).await,
            SpotifyUri::Artist { .. } => Err(Sorry(
                "Artists can't be queued. Link one of their songs or albums instead.".into(),
            )),
            SpotifyUri::Episode { .. } | SpotifyUri::Show { .. } => {
                Err(Sorry("Podcasts can't be queued.".into()))
            }
            other => Err(Sorry(format!(
                "{} links can't be queued.",
                other.item_type()
            ))),
        }
    }

    async fn playlist(&self, user: Option<String>, id: SpotifyId) -> Result<Found, Sorry> {
        let session = self.working().await?;
        let uri = SpotifyUri::Playlist { user, id };
        let playlist = Playlist::get(&session, &uri).await.map_err(|e| {
            tracing::info!("no playlist {uri}: {e}");
            Sorry("I can't find that playlist, or it isn't public.".into())
        })?;
        let songs = playlist.tracks().cloned().collect();
        self.collection(playlist.name().to_owned(), songs).await
    }

    /// The songs of an album or a playlist.
    async fn collection(&self, title: String, uris: Vec<SpotifyUri>) -> Result<Found, Sorry> {
        let all = uris.len();
        let uris = uris
            .into_iter()
            .filter(|uri| matches!(uri, SpotifyUri::Track { .. }));
        let songs = self.songs(uris.take(MOST_SONGS).collect()).await?;
        if songs.is_empty() {
            return Err(Sorry(format!(
                "There's nothing to play in {}.",
                super::plain(&title)
            )));
        }
        let title = match all > MOST_SONGS {
            true => format!("{title} (the first {MOST_SONGS} of {all})"),
            false => title,
        };
        Ok(Found {
            songs,
            title: Some(title),
        })
    }

    /// The songs of these, in the same order, but for those that aren't there.
    async fn songs(&self, uris: Vec<SpotifyUri>) -> Result<Vec<Song>, Sorry> {
        let session = self.working().await?;
        let tracks = stream::iter(uris).map(|uri| {
            let session = session.clone();
            async move { Track::get(&session, &uri).await }
        });
        let tracks: Vec<_> = tracks.buffered(AT_ONCE).collect().await;
        Ok(tracks.iter().flatten().filter_map(song).collect())
    }

    /// The song that Spotify finds first for some words.
    async fn search(&self, words: &str) -> Result<Found, Sorry> {
        let session = self.working().await?;
        let context = session.spclient().get_context(&search_uri(words)).await;
        let context = context.map_err(|e| {
            tracing::warn!("can't search: {e}");
            Sorry(NO_ANSWER.into())
        })?;
        let tracks = context.pages.iter().flat_map(|page| &page.tracks);
        let first = tracks
            .filter_map(|track| SpotifyUri::from_uri(track.uri()).ok())
            .next();
        let Some(uri) = first.filter(|uri| matches!(uri, SpotifyUri::Track { .. })) else {
            return Err(Sorry("I found nothing like that.".into()));
        };
        self.resolve(uri).await
    }

    /// Plays a song into a tape, until it's over or nobody listens anymore.
    async fn play(self, uri: SpotifyUri, tape: Tape, from: Duration) {
        let Ok(session) = self.working().await else {
            return tape.end();
        };
        let config = PlayerConfig {
            // What's lost here can't be made up for later.
            bitrate: Bitrate::Bitrate320,
            // Songs as loud as each other.
            normalisation: true,
            ..Default::default()
        };
        let sink = TapeSink(tape.clone());
        let player = Player::new(config, session, Box::new(NoOpVolume), move || {
            Box::new(sink)
        });
        let mut events = player.get_player_event_channel();
        player.load(
            uri.clone(),
            true,
            from.as_millis().try_into().unwrap_or(u32::MAX),
        );
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None
                    | Some(PlayerEvent::EndOfTrack { .. })
                    | Some(PlayerEvent::Stopped { .. })
                    | Some(PlayerEvent::SessionDisconnected { .. }) => break,
                    Some(PlayerEvent::Unavailable { .. }) => {
                        tracing::info!("{uri} isn't available");
                        break;
                    }
                    _ => {}
                },
                () = tape.closed() => break,
            }
        }
        tape.end();
        player.stop();
        // Dropping it waits for its thread.
        let _ = tokio::task::spawn_blocking(move || drop(player)).await;
        // Whether it tells something about the session.
        if tape.has_begun() {
            self.0.dry.store(0, Ordering::Relaxed);
        } else if tape.was_given_up() || !tape.is_closed() {
            self.0.dry.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Library for Spotify {
    fn find<'a>(&'a self, what: &'a str) -> Finding<'a> {
        Box::pin(Spotify::find(self, what))
    }

    fn load(&self, song: &Song, from: Duration) -> Tape {
        let tape = Tape::new();
        match SpotifyUri::from_uri(&song.id) {
            Ok(uri) => drop(tokio::spawn(self.clone().play(uri, tape.clone(), from))),
            Err(_) => tape.end(),
        }
        tape
    }

    fn search<'a>(&'a self, words: &'a str, covers: &'a Covers) -> Looking<'a, Vec<Music>> {
        Box::pin(async move {
            match self.web() {
                Some(web) => web.search(words, covers).await,
                None => {
                    // Songs only, as the bot finds them.
                    let found = self.search(words).await?;
                    let songs = found
                        .songs
                        .into_iter()
                        .map(|song| super::listed(&song, None));
                    Ok(songs.collect())
                }
            }
        })
    }

    fn browse<'a>(&'a self, uri: &'a str, covers: &'a Covers) -> Looking<'a, (Music, Vec<Music>)> {
        Box::pin(async move {
            let web = self
                .web()
                .ok_or_else(|| Sorry("I can only find songs here.".into()))?;
            web.browse(uri, covers).await
        })
    }

    fn cover<'a>(&'a self, song: &'a Song, covers: &'a Covers) -> Looking<'a, PictureId> {
        Box::pin(async move {
            let none = || Sorry(String::new());
            let id = song.cover.as_deref().ok_or_else(none)?;
            if let Some(known) = covers.known(id) {
                return Ok(known);
            }
            let file = FileId::from_raw(&hex(id).ok_or_else(none)?);
            let session = self.working().await?;
            let content = session
                .spclient()
                .get_image(&file)
                .await
                .map_err(|_| none())?;
            covers.keep_from(id, content.to_vec()).ok_or_else(none)
        })
    }
}

/// librespot doesn't say which cryptography it uses, which those that use the same library
/// differently need to know.
pub(super) fn choose_cryptography() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Bytes, from hexadecimal.
fn hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes().chunks(2);
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    digits.map(byte).collect()
}

/// A song, unless it's something else.
fn song(track: &Track) -> Option<Song> {
    let id = track.id.to_id().ok()?;
    Some(Song {
        id: track.id.to_uri().ok()?,
        title: track.name.clone(),
        artist: track.artists.first().map(|artist| artist.name.clone()),
        length: Duration::from_millis(track.duration.max(0) as u64),
        link: Some(format!("https://open.spotify.com/track/{id}")),
        cover: track
            .album
            .covers
            .iter()
            .min_by_key(|cover| cover.width)
            .and_then(|cover| cover.id.to_base16().ok()),
    })
}

/// What Spotify searches for some words with.
fn search_uri(words: &str) -> String {
    let mut uri = String::from("spotify:search:");
    for byte in words.trim().bytes() {
        match byte {
            b' ' => uri.push('+'),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

/// What the player plays goes on the tape.
struct TapeSink(Tape);

impl Sink for TapeSink {
    fn write(&mut self, packet: AudioPacket, _: &mut Converter) -> SinkResult<()> {
        if let AudioPacket::Samples(samples) = packet {
            let (pairs, _) = samples.as_chunks::<2>();
            let samples: Vec<Sample> = pairs.iter().map(|[l, r]| [*l as f32, *r as f32]).collect();
            // Once nobody listens, the rest is let go.
            self.0.write(&samples);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_are_written_as_spotify_does() {
        assert_eq!(
            search_uri(" never gonna give "),
            "spotify:search:never+gonna+give"
        );
        assert_eq!(search_uri("AC/DC & ü"), "spotify:search:AC%2FDC+%26+%C3%BC");
    }

    /// With real credentials: `KOEYO_SPOTIFY=<folder> cargo test -p koeyo-server -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn spotify_finds_and_plays() {
        let folder = std::env::var("KOEYO_SPOTIFY").expect("KOEYO_SPOTIFY");
        let spotify = Spotify::new(Path::new(&folder), None, None).unwrap();
        for what in [
            "never gonna give you up",
            "https://open.spotify.com/track/4PTG3Z6ehGkBFwjybzWkR8",
            "https://open.spotify.com/album/6N9PS4QXF1D0OWPk0Sxtb4",
            "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M",
        ] {
            let found = spotify.find(what).await.map_err(|s| s.0).unwrap();
            let first = &found.songs[0];
            println!(
                "{what}: {} songs of {:?}: {first:?}",
                found.songs.len(),
                found.title
            );
        }
        let found = spotify
            .find("never gonna give you up")
            .await
            .map_err(|s| s.0)
            .unwrap();
        let tape = spotify.load(&found.songs[0], Duration::ZERO);
        let started = std::time::Instant::now();
        while tape.ready() < 44_100 * 5 {
            assert!(started.elapsed() < Duration::from_secs(30), "nothing came");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("5 s loaded after {:?}", started.elapsed());
        let mut out = vec![[0.0; 2]; 44_100 * 5];
        tape.read(&mut out);
        let loudest = out.iter().flatten().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest > 0.1, "{loudest}");
        tape.close();
    }
}
