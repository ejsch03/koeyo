//! A page isn't opened by the computer's start.

use anyhow::{Result, bail};

pub const fn is_possible() -> bool {
    false
}

pub const fn is_on() -> bool {
    false
}

pub fn set(_on: bool) -> Result<()> {
    bail!("a page can't be opened when the computer starts")
}
