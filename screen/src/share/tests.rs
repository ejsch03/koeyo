use super::*;
use bytes::Bytes;
use koeyo_common::video::Header;

/// Keeps what's sent.
#[derive(Default)]
pub struct Outbox(Mutex<Vec<Bytes>>);

impl Network for Outbox {
    fn send(&self, datagram: Bytes) {
        self.0.lock().unwrap().push(datagram);
    }

    fn rtt(&self) -> Duration {
        Duration::from_millis(20)
    }

    fn room(&self) -> usize {
        1400
    }
}

impl Outbox {
    /// Takes the packets of pictures.
    pub fn video(&self) -> Vec<(Header, Bytes)> {
        let sent = std::mem::take(&mut *self.0.lock().unwrap());
        let packets = sent.iter().filter_map(|datagram| {
            let (kind, _, mut content) = datagram::open(datagram)?;
            Some((Header::take(kind, &mut content)?, content))
        });
        packets.collect()
    }
}

#[test]
fn pictures_come_as_regularly_as_the_screen_shows_them() {
    let of = |wanted, refresh| rhythm(wanted, refresh).round();
    assert_eq!(of(60, Some(60)), 60.0);
    assert_eq!(of(60, Some(144)), 72.0);
    assert_eq!(of(60, Some(165)), 55.0);
    assert_eq!(of(60, Some(240)), 60.0);
    assert_eq!(of(60, Some(75)), 75.0);
    assert_eq!(of(30, Some(144)), 29.0);
    assert_eq!(of(120, Some(60)), 60.0);
    assert_eq!(of(60, None), 60.0);
}
