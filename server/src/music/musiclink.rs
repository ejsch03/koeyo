//! Links from other music services, as Spotify's, by way of [MusicLink](https://musiclink.one).
//! (From kun-bot.)

use super::Sorry;
use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const URL: &str = "https://api.musiclink.one/v2/convert";

/// How long it gets to answer.
const TIMEOUT: Duration = Duration::from_secs(15);

/// How long it's left alone once the month's conversions are spent, before it's asked whether
/// they're back.
const SPENT_FOR: Duration = Duration::from_secs(60 * 60);

pub const SPENT: &str = "I can't take links from anywhere but Spotify anymore this month: \
     the link converter's allowance is used up.";

pub struct MusicLink {
    client: reqwest::Client,
    url: String,
    key: String,
    /// What each link converted to before, or why it didn't. The free tier allows so few
    /// conversions that none are worth spending twice.
    known: Mutex<HashMap<String, Result<String, String>>>,
    spent_until: Mutex<Option<Instant>>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    success: bool,
    data: Option<Converted>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Converted {
    to: Target,
}

#[derive(Deserialize)]
struct Target {
    value: Option<String>,
}

impl MusicLink {
    pub fn new(key: String) -> reqwest::Result<Self> {
        Self::at(URL, key)
    }

    fn at(url: &str, key: String) -> reqwest::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            url: url.to_owned(),
            key,
            known: Mutex::default(),
            spent_until: Mutex::default(),
        })
    }

    /// The Spotify link for whatever `link` points at.
    pub async fn to_spotify(&self, link: &str) -> Result<String, Sorry> {
        if let Some(known) = self.known.lock().unwrap().get(link) {
            return known.clone().map_err(Sorry);
        }
        let spent = *self.spent_until.lock().unwrap();
        if spent.is_some_and(|until| Instant::now() < until) {
            return Err(Sorry(SPENT.into()));
        }
        let answer = self.convert(link).await?;
        let mut known = self.known.lock().unwrap();
        known.insert(link.to_owned(), answer.clone());
        answer.map_err(Sorry)
    }

    /// Asks. `Ok` holds its answer, which may be that there's no such song on Spotify; `Err`
    /// is for asking again later.
    async fn convert(&self, link: &str) -> Result<Result<String, String>, Sorry> {
        // The limit per second is over in about as long as it takes to say so, and is worth
        // waiting out once.
        let mut retried = false;
        loop {
            let response = self
                .client
                .get(&self.url)
                .query(&[("q", link), ("to", "spotify")])
                .bearer_auth(&self.key)
                .send()
                .await
                .map_err(|e| {
                    tracing::warn!(link, "can't reach MusicLink: {e}");
                    Sorry("I can't reach the link converter. Try again later.".into())
                })?;
            let status = response.status();
            let retry_after = response.headers().get(RETRY_AFTER);
            let retry_after = retry_after.and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
            let body = response.bytes().await.unwrap_or_default();
            let reply = serde_json::from_slice::<Reply>(&body).ok();
            let error = reply.as_ref().and_then(|reply| reply.error.clone());
            match status {
                StatusCode::OK => {
                    let converted = reply.filter(|reply| reply.success);
                    let converted = converted.and_then(|reply| reply.data?.to.value);
                    let converted = converted.filter(|value| !value.trim().is_empty());
                    let none = || error.unwrap_or_else(|| "That isn't on Spotify.".into());
                    return Ok(converted.ok_or_else(none));
                }
                StatusCode::TOO_MANY_REQUESTS => match retry_after {
                    // The monthly allowance is the one limit without a time to try again at:
                    // it's back on the 1st.
                    None => {
                        tracing::warn!("MusicLink's allowance is spent");
                        *self.spent_until.lock().unwrap() = Some(Instant::now() + SPENT_FOR);
                        return Err(Sorry(SPENT.into()));
                    }
                    Some(wait) if wait <= 2 && !retried => {
                        retried = true;
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                    }
                    Some(wait) => {
                        let wait = wait.max(1).div_ceil(60);
                        let sorry = format!("Too many links at once. Try again in {wait} min.");
                        return Err(Sorry(sorry));
                    }
                },
                // The key is the problem, which no user can fix.
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    tracing::error!(%status, ?error, "MusicLink refuses the key");
                    return Err(Sorry("The link converter doesn't take my key.".into()));
                }
                // A definite answer about this link.
                StatusCode::BAD_REQUEST
                | StatusCode::NOT_FOUND
                | StatusCode::UNPROCESSABLE_ENTITY => {
                    let why = error.unwrap_or_else(|| "That link isn't on Spotify.".into());
                    return Ok(Err(why));
                }
                _ => {
                    tracing::warn!(link, %status, ?error, "MusicLink failed");
                    let sorry = format!("The link converter failed ({status}). Try again later.");
                    return Err(Sorry(sorry));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const APPLE: &str = "https://music.apple.com/us/song/upgrade/1724876002";
    const SPOTIFY: &str = "https://open.spotify.com/track/2Gq70af8SGlNYY3ADcjwAR";
    const CONVERTED: &str = r#"{"success":true,"data":{"to":{"platform":"spotify","value":"https://open.spotify.com/track/2Gq70af8SGlNYY3ADcjwAR"}}}"#;

    /// Answers each request with the next of `replies`; counts them.
    async fn serve(replies: Vec<(u16, &'static str)>) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v2/convert", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        tokio::spawn(async move {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    request.extend_from_slice(&buf[..n]);
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                assert!(request.contains("authorization: bearer key"), "{request}");
                counted.fetch_add(1, Ordering::SeqCst);
                let reply = format!(
                    "HTTP/1.1 {status} Whatever\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, hits)
    }

    #[tokio::test]
    async fn converts_and_remembers() {
        let (url, hits) = serve(vec![(200, CONVERTED), (404, r#"{"error":"Not there."}"#)]).await;
        let musiclink = MusicLink::at(&url, "key".into()).unwrap();
        for _ in 0..2 {
            assert_eq!(musiclink.to_spotify(APPLE).await.unwrap(), SPOTIFY);
        }
        for _ in 0..2 {
            let sorry = musiclink
                .to_spotify("https://tidal.com/x")
                .await
                .unwrap_err();
            assert_eq!(sorry.0, "Not there.");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_spent_allowance_says_so_and_stops_asking() {
        let (url, hits) = serve(vec![(429, r#"{"error":"Monthly limit reached."}"#)]).await;
        let musiclink = MusicLink::at(&url, "key".into()).unwrap();
        for link in [APPLE, APPLE, "https://www.deezer.com/track/3135556"] {
            assert_eq!(musiclink.to_spotify(link).await.unwrap_err().0, SPENT);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
