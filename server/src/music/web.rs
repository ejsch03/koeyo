//! Spotify's Web API, for what the music channel shows: librespot only searches for songs.

use super::{Covers, Sorry};
use futures_util::future::join_all;
use koeyo_common::proto::{Music, MusicKind, PictureId};
use serde_json::Value;
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How many of each kind a search finds.
const FOUND: usize = 10;

/// How long to wait for a cover.
const COVER_FOR: Duration = Duration::from_secs(4);

/// What Spotify knows an app by: from its developer dashboard.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct App {
    pub client_id: String,
    pub client_secret: String,
}

pub struct Web {
    app: App,
    http: reqwest::Client,
    /// The token, and when it runs out.
    token: Mutex<Option<(String, Instant)>>,
}

impl Web {
    /// Reads `{"client_id": …, "client_secret": …}` from a file.
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        Self::new(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn new(app: App) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            app,
            http,
            token: Mutex::new(None),
        })
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    /// Whether Spotify knows the app. What's wrong, if it doesn't.
    pub async fn check(&self) -> Result<(), Sorry> {
        match self
            .ask_for_token()
            .await
            .map_err(unreachable_spotify)?
            .status()
        {
            status if status.is_client_error() => Err(Sorry(
                "Spotify doesn't know that app. Check its ID and its secret.".into(),
            )),
            _ => self.token().await.map(drop),
        }
    }

    async fn ask_for_token(&self) -> reqwest::Result<reqwest::Response> {
        self.http
            .post("https://accounts.spotify.com/api/token")
            .basic_auth(&self.app.client_id, Some(&self.app.client_secret))
            .form(&[("grant_type", "client_credentials")])
            .send()
            .await
    }

    async fn token(&self) -> Result<String, Sorry> {
        if let Some((token, until)) = &*self.token.lock().unwrap()
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let answer = self
            .ask_for_token()
            .await
            .and_then(|answer| answer.error_for_status());
        let answer: Value = match answer {
            Ok(answer) => json(answer).await.map_err(unreachable_spotify)?,
            Err(e) => return Err(unreachable_spotify(e)),
        };
        let token = answer["access_token"]
            .as_str()
            .ok_or_else(|| Sorry("Spotify didn't let me in.".into()))?;
        let lasts = answer["expires_in"]
            .as_u64()
            .unwrap_or(3600)
            .saturating_sub(60);
        let until = Instant::now() + Duration::from_secs(lasts);
        *self.token.lock().unwrap() = Some((token.to_owned(), until));
        Ok(token.to_owned())
    }

    async fn get(&self, path: &str) -> Result<Value, Sorry> {
        let token = self.token().await?;
        let answer = self
            .http
            .get(format!("https://api.spotify.com/v1/{path}"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(unreachable_spotify)?;
        match answer.status().as_u16() {
            200 => json(answer).await.map_err(unreachable_spotify),
            404 | 400 => Err(Sorry("Spotify doesn't have that.".into())),
            429 => Err(Sorry(
                "Spotify wants me to wait a little: try again soon.".into(),
            )),
            status => {
                tracing::warn!("Spotify answered {status} to {path}");
                Err(Sorry("Spotify didn't answer.".into()))
            }
        }
    }

    pub async fn search(&self, words: &str, covers: &Covers) -> Result<Vec<Music>, Sorry> {
        let words: String = url_encode(words);
        let found = self
            .get(&format!(
                "search?q={words}&type=track,album,playlist,artist&limit={FOUND}"
            ))
            .await?;
        let mut all = Vec::new();
        for (key, kind) in [
            ("tracks", MusicKind::Song),
            ("artists", MusicKind::Artist),
            ("albums", MusicKind::Album),
            ("playlists", MusicKind::Playlist),
        ] {
            let items = found[key]["items"].as_array().into_iter().flatten();
            all.extend(items.filter_map(|item| music(item, kind, None)));
        }
        with_covers(&self.http, covers, all).await
    }

    /// An album or a playlist, and its songs; or an artist, and their albums.
    pub async fn browse(&self, uri: &str, covers: &Covers) -> Result<(Music, Vec<Music>), Sorry> {
        let nothing = || Sorry("Spotify doesn't have that.".into());
        let mut parts = uri.split(':');
        let (Some("spotify"), Some(kind), Some(id), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(nothing());
        };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(nothing());
        }
        // Each with its own cover, if it has one.
        type Found = (Music, Option<String>);
        let (what, inside): (Found, Vec<Found>) = match kind {
            "album" => {
                let album = self.get(&format!("albums/{id}")).await?;
                let what = music(&album, MusicKind::Album, Some(Big)).ok_or_else(nothing)?;
                // (Its songs share its cover.)
                let cover = images(&album).0;
                let songs = album["tracks"]["items"].as_array().into_iter().flatten();
                let songs = songs.filter_map(|song| music(song, MusicKind::Song, None));
                (
                    what,
                    songs
                        .map(|(song, own)| (song, own.or(cover.clone())))
                        .collect(),
                )
            }
            "playlist" => {
                let list = self.get(&format!("playlists/{id}")).await?;
                let what = music(&list, MusicKind::Playlist, Some(Big)).ok_or_else(nothing)?;
                let page = if list["items"]["items"].is_array() {
                    &list["items"]
                } else {
                    &list["tracks"]
                };
                let entries = page["items"].as_array().into_iter().flatten();
                let songs = entries.filter_map(|entry| {
                    let song = if entry["item"].is_object() {
                        &entry["item"]
                    } else {
                        &entry["track"]
                    };
                    if song["type"] != "track" {
                        return None;
                    }
                    music(song, MusicKind::Song, None)
                });
                (what, songs.collect())
            }
            "artist" => {
                let artist = self.get(&format!("artists/{id}")).await?;
                let what = music(&artist, MusicKind::Artist, Some(Big)).ok_or_else(nothing)?;
                let albums = self
                    .get(&format!(
                        "artists/{id}/albums?include_groups=album,single,compilation&limit=50"
                    ))
                    .await?;
                let albums = albums["items"].as_array().into_iter().flatten();
                (
                    what,
                    albums
                        .filter_map(|album| music(album, MusicKind::Album, None))
                        .collect(),
                )
            }
            _ => return Err(nothing()),
        };
        let mut all: Vec<(Music, Option<String>)> = vec![what];
        all.extend(inside);
        let mut all = with_covers(&self.http, covers, all).await?.into_iter();
        let what = all.next().ok_or_else(nothing)?;
        Ok((what, all.collect()))
    }
}

/// A cover that's shown big.
struct Big;

/// Something Spotify told of, and where its cover is.
fn music(item: &Value, kind: MusicKind, big: Option<Big>) -> Option<(Music, Option<String>)> {
    let uri = item["uri"].as_str()?.to_owned();
    let title = item["name"].as_str()?.to_owned();
    let names = |artists: &Value| {
        let names = artists
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["name"].as_str());
        names.collect::<Vec<_>>().join(", ")
    };
    let year = |album: &Value| {
        album["release_date"]
            .as_str()
            .and_then(|date| date.get(..4))
            .map(str::to_owned)
    };
    let about = match kind {
        MusicKind::Song => names(&item["artists"]),
        MusicKind::Album => {
            let mut about = vec![names(&item["artists"])];
            about.extend(year(item));
            if let Some(songs) = item["total_tracks"].as_u64() {
                about.push(format!("{songs} song{}", if songs == 1 { "" } else { "s" }));
            }
            about.retain(|part| !part.is_empty());
            about.join(" · ")
        }
        MusicKind::Playlist => {
            let by = item["owner"]["display_name"].as_str().unwrap_or_default();
            let songs = item["items"]["total"]
                .as_u64()
                .or(item["tracks"]["total"].as_u64());
            let mut about = vec![format!("By {by}")];
            about.extend(songs.map(|songs| format!("{songs} songs")));
            about.join(" · ")
        }
        MusicKind::Artist => "Artist".into(),
    };
    let (small, large) = images(item);
    let cover = if big.is_some() { large } else { small };
    let cover = cover.or_else(|| images(&item["album"]).0);
    let length_ms = item["duration_ms"].as_u64().unwrap_or(0);
    let music = Music {
        uri,
        kind,
        title,
        about,
        length_ms,
        picture: None,
    };
    Some((music, cover))
}

/// Where its small and large covers are: the smallest of at least 64 pixels, and of at least
/// 240.
fn images(item: &Value) -> (Option<String>, Option<String>) {
    let mut all: Vec<(u64, &str)> = item["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| {
            Some((
                image["width"].as_u64().unwrap_or(300),
                image["url"].as_str()?,
            ))
        })
        .collect();
    all.sort();
    let at_least = |size| {
        let found = all.iter().find(|(width, _)| *width >= size).or(all.last());
        found.map(|(_, url)| (*url).to_owned())
    };
    (at_least(64), at_least(240))
}

/// Fetches the covers of what was found, which are kept for clients to ask for.
async fn with_covers(
    http: &reqwest::Client,
    covers: &Covers,
    found: Vec<(Music, Option<String>)>,
) -> Result<Vec<Music>, Sorry> {
    let fetch = |url: Option<String>| async move {
        let url = url?;
        if let Some(id) = covers.known(&url) {
            return Some(id);
        }
        // Only Spotify's own pictures.
        if !url.starts_with("https://i.scdn.co/") && !url.starts_with("https://mosaic.scdn.co/") {
            return None;
        }
        let got = tokio::time::timeout(COVER_FOR, async {
            http.get(&url).send().await?.bytes().await
        })
        .await;
        let content = got.ok()?.ok()?;
        covers.keep_from(&url, content.to_vec())
    };
    let (found, urls): (Vec<Music>, Vec<Option<String>>) = found.into_iter().unzip();
    let pictures: Vec<Option<PictureId>> = join_all(urls.into_iter().map(fetch)).await;
    let with = |(music, picture)| Music { picture, ..music };
    Ok(found.into_iter().zip(pictures).map(with).collect())
}

/// What an answer says.
pub async fn json(answer: reqwest::Response) -> Result<Value, reqwest::Error> {
    let bytes = answer.bytes().await?;
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn unreachable_spotify(e: reqwest::Error) -> Sorry {
    tracing::warn!("can't reach Spotify: {e}");
    Sorry("I can't reach Spotify right now.".into())
}

/// Words, as a URL has them.
pub fn url_encode(words: &str) -> String {
    let mut encoded = String::new();
    for byte in words.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn albums_tell_who_when_and_how_many() {
        let album = json!({
            "uri": "spotify:album:x", "name": "Discovery", "release_date": "2001-03-12",
            "total_tracks": 14, "artists": [{"name": "Daft Punk"}],
            "images": [{"url": "https://i.scdn.co/big", "width": 640}, {"url": "https://i.scdn.co/small", "width": 64}, {"url": "https://i.scdn.co/mid", "width": 300}],
        });
        let (music, cover) = music(&album, MusicKind::Album, None).unwrap();
        assert_eq!(music.about, "Daft Punk · 2001 · 14 songs");
        assert_eq!(cover.as_deref(), Some("https://i.scdn.co/small"));
        let (_, cover) = super::music(&album, MusicKind::Album, Some(Big)).unwrap();
        assert_eq!(cover.as_deref(), Some("https://i.scdn.co/mid"));
    }

    #[test]
    fn songs_have_their_albums_covers() {
        let song = json!({
            "uri": "spotify:track:y", "name": "One More Time", "duration_ms": 320357,
            "artists": [{"name": "Daft Punk"}, {"name": "Romanthony"}],
            "album": {"images": [{"url": "https://i.scdn.co/a", "width": 64}]},
        });
        let (music, cover) = music(&song, MusicKind::Song, None).unwrap();
        assert_eq!(music.about, "Daft Punk, Romanthony");
        assert_eq!(music.length_ms, 320357);
        assert_eq!(cover.as_deref(), Some("https://i.scdn.co/a"));
        // Spotify leaves holes in what it finds.
        assert!(super::music(&Value::Null, MusicKind::Playlist, None).is_none());
    }

    #[test]
    fn words_are_encoded() {
        assert_eq!(url_encode("daft punk & co"), "daft%20punk%20%26%20co");
    }
}
