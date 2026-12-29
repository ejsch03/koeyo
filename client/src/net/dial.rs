//! Finding the server, and connecting to it.

use super::other_version;
use anyhow::{Result, anyhow};
use koeyo_common::{
    net::{self, Connection, Fingerprint},
    proto::DEFAULT_PORT,
};
use quinn::Endpoint;
use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::lookup_host,
    task::JoinSet,
    time::{sleep, timeout},
};

/// How long each of a server's addresses has to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long each has before the next one is tried as well.
const HEAD_START: Duration = Duration::from_millis(250);

/// Who connects, and has to last as long as the connection.
pub struct Dialer(Endpoint);

impl Dialer {
    pub fn new() -> Result<Self> {
        let endpoint = net::client().map_err(|e| anyhow!("Can't use the network: {e}."))?;
        Ok(Self(endpoint))
    }

    pub async fn dial(&self, address: &str) -> Result<(Connection, Fingerprint)> {
        let addrs = resolve(address)
            .await
            .map_err(|e| anyhow!("Can't find {address}: {e}."))?;
        dial_any(&self.0, address, addrs).await
    }

    /// Waits until the server has heard that a connection was closed.
    pub async fn rest(&self) {
        self.0.wait_idle().await;
    }
}

/// Connects to whichever of `addrs`, which `address` stands for, answers first.
async fn dial_any(
    endpoint: &Endpoint,
    address: &str,
    addrs: Vec<SocketAddr>,
) -> Result<(Connection, Fingerprint)> {
    // One that doesn't work may just never answer, such as an IPv6 address where only IPv4
    // gets through. So don't wait for that, and take the first that answers.
    let mut attempts = JoinSet::new();
    for (start, addr) in (0..).map(|i| HEAD_START * i).zip(addrs) {
        let endpoint = endpoint.clone();
        attempts.spawn(async move {
            sleep(start).await;
            timeout(CONNECT_TIMEOUT, net::connect(&endpoint, addr)).await
        });
    }
    let mut failed = anyhow!("Can't find {address}.");
    while let Some(attempt) = attempts.join_next().await {
        failed = match attempt? {
            Ok(Ok(connected)) => return Ok(connected),
            Ok(Err(e)) if net::is_other_version(&*e) => return Err(other_version()),
            Ok(Err(e)) => anyhow!("Can't connect to {address}: {e}."),
            Err(_) => anyhow!("No answer from {address}. Is the server running?"),
        };
    }
    Err(failed)
}

/// The addresses that `address` stands for: a host's name or an IP address, and a port if it
/// isn't the usual one.
async fn resolve(address: &str) -> io::Result<Vec<SocketAddr>> {
    let bare = address.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![(ip, DEFAULT_PORT).into()]);
    }
    Ok(match address.contains(':') {
        true => lookup_host(address).await?.collect(),
        false => lookup_host((address, DEFAULT_PORT)).await?.collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn silent_addresses_hold_nothing_up() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let any = "127.0.0.1:0".parse().unwrap();
        let server = net::listen(any, net::Identity::generate().unwrap()).unwrap();
        let addrs = vec![silent.local_addr().unwrap(), server.local_addr().unwrap()];
        tokio::spawn(async move { server.accept().await.unwrap().await });
        let endpoint = net::client().unwrap();
        let start = Instant::now();
        dial_any(&endpoint, "both", addrs).await.unwrap();
        assert!(start.elapsed() < CONNECT_TIMEOUT / 2);
    }

    #[tokio::test]
    async fn addresses_may_leave_out_the_port() {
        for (address, expected) in [
            ("127.0.0.1", "127.0.0.1:54288"),
            ("127.0.0.1:99", "127.0.0.1:99"),
            ("::1", "[::1]:54288"),
            ("[::1]", "[::1]:54288"),
            ("[::1]:99", "[::1]:99"),
        ] {
            let resolved = resolve(address).await.unwrap();
            assert_eq!(resolved, [expected.parse().unwrap()], "{address}");
        }
        let port = |addrs: Vec<SocketAddr>| addrs[0].port();
        assert_eq!(port(resolve("localhost").await.unwrap()), DEFAULT_PORT);
        assert_eq!(port(resolve("localhost:99").await.unwrap()), 99);
        assert!(resolve("localhost:port").await.is_err());
    }
}
