//! What was asked for: a Spotify link, a link to elsewhere, or words to search for. (From
//! kun-bot.)

use super::Sorry;
use librespot_core::{SpotifyId, SpotifyUri};

/// Hosts that serve Spotify links. `play.spotify.com` is the old web player and
/// still shows up in links people have had saved for years.
const SPOTIFY_HOSTS: [&str; 2] = ["open.spotify.com", "play.spotify.com"];

/// Characters a link picks up from the surrounding message: Discord's `<...>`
/// embed suppression, or a quoted paste.
const WRAPPERS: [char; 4] = ['<', '>', '"', '\''];

/// What a `play` argument turned out to be.
#[derive(Debug)]
pub enum Query {
    /// A link or `spotify:` uri naming a specific resource.
    Uri(SpotifyUri),
    /// A bare 22-character base62 id. Nothing in the input says what kind of
    /// resource it is, so the caller has to probe for it.
    BareId(SpotifyId),
    /// A link to anywhere but Spotify, which may still have an equivalent
    /// there.
    Elsewhere(String),
    /// Anything else: free text to search for.
    Text,
}

/// Works out what the user pasted.
///
/// Spotify hands out links in more shapes than the share button's
/// `https://open.spotify.com/playlist/{id}?si=...`: localised pages carry a
/// market prefix (`/intl-de/track/{id}`), embeds carry a wrapper segment,
/// playlists still appear in the legacy `/user/{name}/playlist/{id}` form, and
/// "Copy Spotify URI" produces `spotify:playlist:{id}`. All of them are
/// accepted here. A link to some other site is passed on to be converted, and
/// anything that isn't a link at all falls through to a text search.
pub fn parse_query(input: &str) -> Result<Query, Sorry> {
    let input = input.trim();

    // the link may be the whole argument or sit among other words
    for token in std::iter::once(input).chain(input.split_whitespace()) {
        let token = token.trim_matches(WRAPPERS);

        if token.starts_with("spotify:") {
            return SpotifyUri::from_uri(token)
                .map(Query::Uri)
                .map_err(|_| Sorry(format!("`{token}` isn't a Spotify link that I know.")));
        }
        if let Some(path) = spotify_path(token) {
            return parse_path(path).map(Query::Uri);
        }
    }

    // a raw id, which is the only thing a playlist id can be pasted as
    if let Ok(id) = SpotifyId::from_base62(input) {
        return Ok(Query::BareId(id));
    }

    // only once nothing in the input pointed at Spotify itself
    if let Some(link) = input
        .split_whitespace()
        .map(|token| token.trim_matches(WRAPPERS))
        .find(|token| is_web_link(token))
    {
        return Ok(Query::Elsewhere(link.to_owned()));
    }

    Ok(Query::Text)
}

/// Whether the token is a web link, going by its scheme. Without one it could
/// as well be a song called "Dr.Dre".
fn is_web_link(token: &str) -> bool {
    ["https://", "http://"].iter().any(|scheme| {
        token.len() > scheme.len()
            && token
                .get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// Strips the scheme and host off a Spotify link, returning the path. `None`
/// when the token doesn't point at Spotify.
fn spotify_path(token: &str) -> Option<&str> {
    let rest = token
        .strip_prefix("https://")
        .or_else(|| token.strip_prefix("http://"))
        .unwrap_or(token);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);

    let path = SPOTIFY_HOSTS
        .iter()
        .find_map(|host| rest.strip_prefix(host))?;

    // guard against a host that merely starts with one of ours
    let path = if path.is_empty() {
        path
    } else {
        path.strip_prefix('/')?
    };

    // `?si=...` and `#...` carry no routing information
    Some(path.split(['?', '#']).next().unwrap_or_default())
}

/// Turns the path of a Spotify link into the resource it names.
fn parse_path(path: &str) -> Result<SpotifyUri, Sorry> {
    let mut segments = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<&str>>();

    // the market prefix on localised pages and the wrapper on embed links sit
    // in front of the resource without changing what is being linked
    while segments
        .first()
        .is_some_and(|s| s.starts_with("intl-") || s.starts_with("embed"))
    {
        segments.remove(0);
    }

    // the legacy playlist form is `/user/{name}/playlist/{id}`
    let (user, segments) = match segments.as_slice() {
        ["user", name, rest @ ..] if rest.len() >= 2 => (Some((*name).to_owned()), rest),
        rest => (None, rest),
    };

    let [kind, id, ..] = segments else {
        return Err(Sorry(format!("`{path}` doesn't name anything playable.")));
    };

    let spotify_id = SpotifyId::from_base62(id)
        .map_err(|_| Sorry(format!("`{id}` isn't a Spotify id.")))?;

    Ok(match *kind {
        "track" => SpotifyUri::Track { id: spotify_id },
        "playlist" => SpotifyUri::Playlist {
            user,
            id: spotify_id,
        },
        "album" => SpotifyUri::Album { id: spotify_id },
        "artist" => SpotifyUri::Artist { id: spotify_id },
        "episode" => SpotifyUri::Episode { id: spotify_id },
        "show" => SpotifyUri::Show { id: spotify_id },
        other => SpotifyUri::Unknown {
            kind: other.to_owned().into(),
            id: (*id).to_owned(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYLIST: &str = "37i9dQZF1DXcBWIGoYBM5M";
    const TRACK: &str = "5sWHDYs0csV6RS48xBl0tH";

    fn uri(input: &str) -> SpotifyUri {
        match parse_query(input) {
            Ok(Query::Uri(uri)) => uri,
            other => panic!("{input:?} parsed as {other:?}"),
        }
    }

    fn playlist(id: &str, user: Option<&str>) -> SpotifyUri {
        SpotifyUri::Playlist {
            user: user.map(str::to_owned),
            id: SpotifyId::from_base62(id).unwrap(),
        }
    }

    #[test]
    fn playlist_links() {
        let expected = playlist(PLAYLIST, None);

        for input in [
            format!("https://open.spotify.com/playlist/{PLAYLIST}"),
            format!("https://open.spotify.com/playlist/{PLAYLIST}?si=abc123&pt=xyz"),
            format!("http://open.spotify.com/playlist/{PLAYLIST}/"),
            format!("open.spotify.com/playlist/{PLAYLIST}"),
            format!("https://www.open.spotify.com/playlist/{PLAYLIST}"),
            format!("https://play.spotify.com/playlist/{PLAYLIST}"),
            format!("https://open.spotify.com/intl-de/playlist/{PLAYLIST}"),
            format!("https://open.spotify.com/embed/playlist/{PLAYLIST}"),
            format!("<https://open.spotify.com/playlist/{PLAYLIST}>"),
            format!("play this https://open.spotify.com/playlist/{PLAYLIST} thanks"),
            format!("spotify:playlist:{PLAYLIST}"),
        ] {
            assert_eq!(uri(&input), expected, "{input}");
        }
    }

    #[test]
    fn legacy_user_playlist_link() {
        assert_eq!(
            uri(&format!(
                "https://open.spotify.com/user/spotify/playlist/{PLAYLIST}"
            )),
            playlist(PLAYLIST, Some("spotify"))
        );
        assert_eq!(
            uri(&format!("spotify:user:spotify:playlist:{PLAYLIST}")),
            playlist(PLAYLIST, Some("spotify"))
        );
    }

    #[test]
    fn other_resource_links() {
        let id = SpotifyId::from_base62(TRACK).unwrap();

        assert_eq!(
            uri(&format!("https://open.spotify.com/track/{TRACK}?si=x")),
            SpotifyUri::Track { id }
        );
        assert_eq!(
            uri(&format!("https://open.spotify.com/intl-pt/album/{TRACK}")),
            SpotifyUri::Album { id }
        );
        assert_eq!(
            uri(&format!("https://open.spotify.com/artist/{TRACK}")),
            SpotifyUri::Artist { id }
        );
    }

    #[test]
    fn bare_id() {
        let Ok(Query::BareId(id)) = parse_query(PLAYLIST) else {
            panic!("bare id not recognised")
        };
        assert_eq!(id, SpotifyId::from_base62(PLAYLIST).unwrap());
    }

    #[test]
    fn links_elsewhere() {
        let elsewhere = |input: &str| match parse_query(input) {
            Ok(Query::Elsewhere(link)) => link,
            other => panic!("{input:?} parsed as {other:?}"),
        };
        let apple = "https://music.apple.com/us/song/upgrade/1724876002";

        assert_eq!(elsewhere(apple), apple);
        assert_eq!(elsewhere(&format!("<{apple}>")), apple);
        assert_eq!(elsewhere(&format!("play {apple} please")), apple);
        assert_eq!(
            elsewhere("HTTP://www.deezer.com/track/3135556"),
            "HTTP://www.deezer.com/track/3135556"
        );

        // spotify's own link wins wherever it is
        assert_eq!(
            uri(&format!("{apple} https://open.spotify.com/track/{TRACK}")),
            SpotifyUri::Track {
                id: SpotifyId::from_base62(TRACK).unwrap()
            }
        );
        // a bare scheme is no link
        assert!(matches!(parse_query("https://"), Ok(Query::Text)));
    }

    #[test]
    fn free_text() {
        for input in ["never gonna give you up", "open.spotifyx.com/playlist/x"] {
            assert!(matches!(parse_query(input), Ok(Query::Text)), "{input}");
        }
    }

    #[test]
    fn malformed_links_are_rejected() {
        for input in [
            "https://open.spotify.com/playlist/not-an-id",
            "https://open.spotify.com/playlist",
            "https://open.spotify.com/",
        ] {
            assert!(parse_query(input).is_err(), "{input}");
        }
    }
}
