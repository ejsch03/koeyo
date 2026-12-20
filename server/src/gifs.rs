//! GIFs from KLIPY, by way of the server: the key stays here, and nobody's address goes there.

use crate::music::web::url_encode;
use koeyo_common::proto::{Gif, MAX_FILE, UserId};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

/// How many one search shows.
const SHOWN: usize = 30;

/// How many GIFs are remembered from searches, so they can be sent.
const REMEMBERED: usize = 3000;

/// How many previews are kept: they have about 100 KB each.
const PREVIEWS: usize = 300;

/// Where it's asked, in the shape Tenor had.
const KLIPY: &str = "https://api.klipy.com/v2";

pub struct Gifs {
    key: String,
    http: reqwest::Client,
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    /// By their ids: where their preview is, and where they are.
    shown: HashMap<String, Links>,
    order: VecDeque<String>,
    previews: HashMap<String, Vec<u8>>,
    preview_order: VecDeque<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Links {
    preview: String,
    full: String,
    title: String,
}

/// A GIF to post.
pub struct Got {
    pub name: String,
    pub content: Vec<u8>,
}

impl Gifs {
    pub fn new(key: String) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            key,
            http,
            kept: Mutex::default(),
        })
    }

    /// GIFs for some words, or what's popular. `who` tells KLIPY people apart, but not who
    /// they are.
    pub async fn find(&self, words: &str, who: UserId) -> Result<Vec<Gif>, String> {
        let words = words.trim();
        let what = match words.is_empty() {
            true => "featured?".to_owned(),
            false => format!("search?q={}&", url_encode(words)),
        };
        let url = format!(
            "{KLIPY}/{what}key={}&limit={SHOWN}&media_filter=gif,tinygif&contentfilter=medium&client_key=koeyo&customer_id=u{}",
            self.key, who.0
        );
        let answer = self.http.get(url).send().await.map_err(unreachable)?;
        if !answer.status().is_success() {
            tracing::warn!("KLIPY answered {}", answer.status());
            return Err("KLIPY didn't answer: try again soon.".into());
        }
        let answer: Value = crate::music::web::json(answer).await.map_err(unreachable)?;
        let found = parse(&answer);
        let mut kept = self.kept.lock().unwrap();
        let gifs = found.into_iter().map(|(gif, links)| {
            if kept.shown.insert(gif.id.clone(), links).is_none() {
                kept.order.push_back(gif.id.clone());
            }
            gif
        });
        let gifs = gifs.collect();
        while kept.order.len() > REMEMBERED {
            let oldest = kept.order.pop_front().expect("there are some");
            kept.shown.remove(&oldest);
        }
        Ok(gifs)
    }

    /// What a GIF that was found looks like, small.
    pub async fn preview(&self, id: &str) -> Option<Vec<u8>> {
        let url = {
            let kept = self.kept.lock().unwrap();
            if let Some(preview) = kept.previews.get(id) {
                return Some(preview.clone());
            }
            kept.shown.get(id)?.preview.clone()
        };
        let content = self.fetch(&url).await?;
        let mut kept = self.kept.lock().unwrap();
        if kept
            .previews
            .insert(id.to_owned(), content.clone())
            .is_none()
        {
            kept.preview_order.push_back(id.to_owned());
        }
        while kept.preview_order.len() > PREVIEWS {
            let oldest = kept.preview_order.pop_front().expect("there are some");
            kept.previews.remove(&oldest);
        }
        Some(content)
    }

    /// A GIF that was found, as it's posted.
    pub async fn get(&self, id: &str) -> Option<Got> {
        let links = self.kept.lock().unwrap().shown.get(id)?.clone();
        let content = self.fetch(&links.full).await?;
        let title: String = links
            .title
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == ' ')
            .collect();
        let title = title
            .split_whitespace()
            .take(6)
            .collect::<Vec<_>>()
            .join("-");
        let name = if title.is_empty() {
            "gif".into()
        } else {
            title.to_lowercase()
        };
        Some(Got {
            name: format!("{name}.gif"),
            content,
        })
    }

    async fn fetch(&self, url: &str) -> Option<Vec<u8>> {
        let mut answer = self
            .http
            .get(url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut content = Vec::new();
        while let Some(chunk) = answer.chunk().await.ok()? {
            content.extend_from_slice(&chunk);
            if content.len() as u64 > MAX_FILE {
                return None;
            }
        }
        content.starts_with(b"GIF8").then_some(content)
    }
}

/// What KLIPY found, in the shape Tenor had.
fn parse(answer: &Value) -> Vec<(Gif, Links)> {
    let results = answer["results"].as_array().into_iter().flatten();
    let gif = |result: &Value| {
        let formats = &result["media_formats"];
        let preview = ["tinygif", "nanogif", "gif"]
            .iter()
            .map(|f| &formats[*f])
            .find(|f| f["url"].is_string())?;
        let full = ["gif", "mediumgif", "tinygif"]
            .iter()
            .map(|f| &formats[*f])
            .find(|f| f["url"].is_string())?;
        let id = result["id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| result["id"].as_u64().map(|id| id.to_string()))?;
        let dims = |format: &Value, at: usize| format["dims"][at].as_u64().unwrap_or(100) as u32;
        // KLIPY leaves the description empty, and names it in the title.
        let said = |key: &str| result[key].as_str().filter(|s| !s.trim().is_empty());
        let title = said("content_description")
            .or(said("title"))
            .unwrap_or_default();
        let gif = Gif {
            id: id.clone(),
            title: title.to_owned(),
            width: dims(preview, 0),
            height: dims(preview, 1),
        };
        let links = Links {
            preview: preview["url"].as_str()?.to_owned(),
            full: full["url"].as_str()?.to_owned(),
            title: title.to_owned(),
        };
        // Only theirs, over HTTPS.
        let fine = |url: &str| url.starts_with("https://");
        (fine(&links.preview) && fine(&links.full) && id.len() <= 64).then_some((gif, links))
    };
    results.filter_map(gif).collect()
}

fn unreachable(e: reqwest::Error) -> String {
    tracing::warn!("can't reach KLIPY: {e}");
    "KLIPY can't be reached right now.".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_klipy_finds_is_read() {
        let answer = json!({
            "results": [
                {
                    "id": "123", "content_description": "Cat Typing",
                    "media_formats": {
                        "gif": {"url": "https://static.klipy.com/a.gif", "dims": [480, 270], "size": 900000},
                        "tinygif": {"url": "https://static.klipy.com/a-tiny.gif", "dims": [220, 124], "size": 90000},
                    },
                },
                {"id": "nothing", "media_formats": {}},
                {
                    "id": "456", "content_description": "", "title": "Chatty Cat",
                    "media_formats": {"tinygif": {"url": "https://static.klipy.com/c.gif", "dims": [220, 229]}, "gif": {"url": "https://static.klipy.com/d.gif", "dims": [1, 1]}},
                },
                {"id": "plain", "media_formats": {"gif": {"url": "http://elsewhere/b.gif", "dims": [1, 1]}}},
            ],
            "next": "20",
        });
        let found = parse(&answer);
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].0.title, "Chatty Cat");
        let (gif, links) = &found[0];
        assert_eq!((gif.id.as_str(), gif.width, gif.height), ("123", 220, 124));
        assert_eq!(gif.title, "Cat Typing");
        assert_eq!(links.full, "https://static.klipy.com/a.gif");
        assert_eq!(links.preview, "https://static.klipy.com/a-tiny.gif");
    }
}
