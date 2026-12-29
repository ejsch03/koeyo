//! Finding the server, and connecting to it, as browsers do.

use anyhow::{Result, anyhow, bail};
use koeyo_common::{
    net::{self, Connection, Fingerprint},
    proto::DEFAULT_PORT,
    time::{Duration, timeout},
};

/// How long a server has to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

pub struct Dialer;

impl Dialer {
    pub fn new() -> Result<Self> {
        if !net::is_possible() {
            bail!(
                "This browser can't connect to koeyo's servers: it has no WebTransport. Current \
                 versions of Chrome, Edge, Firefox and Safari do."
            );
        }
        Ok(Self)
    }

    pub async fn dial(&self, address: &str) -> Result<(Connection, Fingerprint)> {
        let (name, port) =
            split(address).ok_or_else(|| anyhow!("{address} isn't a server's address."))?;
        match timeout(CONNECT_TIMEOUT, net::connect(name, port)).await {
            Ok(Ok(connected)) => Ok(connected),
            // (Browsers don't say what it was.)
            Ok(Err(_)) => Err(anyhow!(
                "Can't connect to {address}. Is the server running, and is it set up for browsers?"
            )),
            Err(_) => Err(anyhow!("No answer from {address}. Is the server running?")),
        }
    }

    /// (The browser sees to it that the server hears of what was closed.)
    pub async fn rest(&self) {}
}

/// A server's name and its port, which may be left out.
fn split(address: &str) -> Option<(&str, u16)> {
    let (name, port) = match address.rsplit_once(':') {
        // (An IPv6 address has some of its own.)
        Some((name, port)) if !name.contains(':') || name.ends_with(']') => {
            (name, port.parse().ok()?)
        }
        _ => (address, DEFAULT_PORT),
    };
    let is_plain = |c: char| c.is_alphanumeric() || ".-_:[]".contains(c);
    (!name.is_empty() && name.chars().all(is_plain)).then_some((name, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_may_leave_out_the_port() {
        assert_eq!(split("koeyo.example"), Some(("koeyo.example", 54288)));
        assert_eq!(split("koeyo.example:99"), Some(("koeyo.example", 99)));
        assert_eq!(split("[::1]:99"), Some(("[::1]", 99)));
        assert_eq!(split("[::1]"), Some(("[::1]", 54288)));
        for wrong in ["", ":99", "a:b", "a/b", "a b", "a?b=c", "a@b", "a:99999"] {
            assert_eq!(split(wrong), None, "{wrong}");
        }
    }
}
