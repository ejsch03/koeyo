#[cfg(not(target_arch = "wasm32"))]
mod congestion;
pub mod datagram;
mod ended;
pub mod input;
#[cfg_attr(target_arch = "wasm32", path = "browser.rs")]
pub mod net;
pub mod proto;
pub mod rate;
pub mod sound;
pub mod time;
pub mod util;
pub mod video;
pub mod voice;
#[cfg(not(target_arch = "wasm32"))]
mod web;
pub mod wire;
