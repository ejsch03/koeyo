//! Links, which open in another tab.

use super::page;

pub fn open(link: &str) {
    // (The page that opens isn't to know, nor to have a hold on, the one that it's opened from.)
    let window = page::window();
    let _ = window.open_with_url_and_target_and_features(link, "_blank", "noopener,noreferrer");
}
