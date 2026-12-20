//! Pictures of what's on Spotify, kept for a while for clients to ask for like any other.

use koeyo_common::proto::{PictureId, check_picture};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

/// How many are kept: at about 5 KB each, 20 MB.
const MOST: usize = 4000;

#[derive(Default)]
pub struct Covers(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    all: HashMap<PictureId, Vec<u8>>,
    /// Where they came from.
    from: HashMap<String, PictureId>,
    /// The oldest first.
    order: VecDeque<PictureId>,
}

impl Covers {
    /// Keeps a picture. `None` if it can't be one.
    pub fn keep(&self, content: Vec<u8>) -> Option<PictureId> {
        check_picture(&content).ok()?;
        let id = PictureId::of(&content);
        let mut kept = self.0.lock().unwrap();
        if kept.all.insert(id, content).is_none() {
            kept.order.push_back(id);
        }
        while kept.order.len() > MOST {
            let oldest = kept.order.pop_front().expect("there are some");
            kept.all.remove(&oldest);
        }
        Some(id)
    }

    /// Keeps a picture from somewhere, which needn't be fetched again.
    pub fn keep_from(&self, url: &str, content: Vec<u8>) -> Option<PictureId> {
        let id = self.keep(content)?;
        let mut kept = self.0.lock().unwrap();
        if kept.from.len() >= MOST {
            kept.from.clear();
        }
        kept.from.insert(url.to_owned(), id);
        Some(id)
    }

    /// What was kept from there, if it still is.
    pub fn known(&self, url: &str) -> Option<PictureId> {
        let kept = self.0.lock().unwrap();
        kept.from
            .get(url)
            .copied()
            .filter(|id| kept.all.contains_key(id))
    }

    pub fn get(&self, id: PictureId) -> Option<Vec<u8>> {
        self.0.lock().unwrap().all.get(&id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_are_kept() {
        let covers = Covers::default();
        let png = |n: usize| {
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            png.extend(n.to_le_bytes());
            png
        };
        let first = covers.keep(png(0)).unwrap();
        assert_eq!(covers.get(first), Some(png(0)));
        assert_eq!(covers.keep(b"nonsense".to_vec()), None);
        for n in 1..=MOST {
            covers.keep(png(n));
        }
        assert_eq!(covers.get(first), None);
        assert!(covers.get(PictureId::of(&png(MOST))).is_some());
    }
}
