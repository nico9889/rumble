//! Asks servers for their users and latency without connecting to them, for the server list (STEP 9.21).
//!
//! Every request shows the user's address to the server, so nothing here starts by itself: the caller names the servers
//! and stops the asking by dropping the receiver of the answers.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use mumble_client::server_ping::{request_datagrams, ServerInfo};
use tokio::net::UdpSocket;
use tokio::time::{Instant, MissedTickBehavior};

use crate::net::voice::udp_bind_addr_for;

/// How often each server is asked.
const INTERVAL: Duration = Duration::from_secs(5);
/// How long an answer may take. Shorter than [`INTERVAL`], so that requests do not overlap.
const TIMEOUT: Duration = Duration::from_secs(4);
/// The latency shown is the mean of this many answers.
const AVERAGED: usize = 6;
/// How many requests in a row must stay without an answer: one can get lost on the way.
const SILENT_AFTER: u32 = 2;

/// A server's host name or address, and its port.
pub type ServerAddress = (String, u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerStatus {
    Answered { users: u32, max_users: u32, latency: Duration },
    /// The server is off, cannot be reached, or does not answer such requests.
    Silent,
}

/// Asks `server` again and again until nobody listens to `answers` any more.
pub(super) async fn watch(server: ServerAddress, answers: async_channel::Sender<(ServerAddress, ServerStatus)>) {
    tokio::select! {
        () = ask_repeatedly(&server, &answers) => {}
        () = answers.closed() => {}
    }
}

async fn ask_repeatedly(server: &ServerAddress, answers: &async_channel::Sender<(ServerAddress, ServerStatus)>) {
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut addresses = VecDeque::new();
    let mut history = History::default();
    loop {
        ticks.tick().await;
        if addresses.is_empty() {
            match tokio::net::lookup_host((server.0.as_str(), server.1)).await {
                Ok(found) => addresses.extend(found),
                Err(e) => tracing::debug!("cannot resolve {}: {e}", server.0),
            }
        }
        let answer = match addresses.front() {
            Some(address) => ask(*address).await.unwrap_or_else(|e| {
                tracing::debug!("cannot ask {address}: {e}");
                None
            }),
            None => None,
        };
        if answer.is_none() {
            // The next of its addresses, and when none is left the name is resolved again.
            addresses.pop_front();
        }
        let Some(status) = history.add(answer) else { continue };
        if answers.send((server.clone(), status)).await.is_err() {
            return;
        }
    }
}

/// One request. `None` when no answer came in time.
async fn ask(address: SocketAddr) -> std::io::Result<Option<(ServerInfo, Duration)>> {
    let socket = UdpSocket::bind(udp_bind_addr_for(address)).await?;
    // The system then drops datagrams from anyone else.
    socket.connect(address).await?;
    // Random, so that nobody who forges the sender's address can guess it.
    let timestamp: u64 = rand::random();
    let sent = Instant::now();
    for datagram in request_datagrams(timestamp) {
        socket.send(&datagram).await?;
    }
    let answer = async {
        let mut buffer = [0; 512];
        loop {
            let length = socket.recv(&mut buffer).await?;
            if let Some(info) = ServerInfo::parse(&buffer[..length]).filter(|info| info.timestamp == timestamp) {
                return Ok((info, sent.elapsed()));
            }
        }
    };
    tokio::time::timeout(TIMEOUT, answer).await.map_or(Ok(None), |answer: std::io::Result<_>| answer.map(Some))
}

/// The last answers of a server.
#[derive(Debug, Default)]
struct History {
    latencies: VecDeque<Duration>,
    missed: u32,
}

impl History {
    /// What to show after another request; `None` when that did not change.
    fn add(&mut self, answer: Option<(ServerInfo, Duration)>) -> Option<ServerStatus> {
        let Some((info, latency)) = answer else {
            self.missed = self.missed.saturating_add(1);
            return (self.missed == SILENT_AFTER).then(|| {
                self.latencies.clear();
                ServerStatus::Silent
            });
        };
        self.missed = 0;
        self.latencies.truncate(AVERAGED - 1);
        self.latencies.push_front(latency);
        let mean = self.latencies.iter().sum::<Duration>() / self.latencies.len() as u32;
        Some(ServerStatus::Answered { users: info.users, max_users: info.max_users, latency: mean })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer in the form used before Mumble 1.5.
    fn answer(timestamp: u64, users: u32) -> Vec<u8> {
        let mut datagram = vec![0, 1, 4, 0];
        datagram.extend_from_slice(&timestamp.to_le_bytes());
        for number in [users, 10, 72_000] {
            datagram.extend_from_slice(&u32::to_be_bytes(number));
        }
        datagram
    }

    #[tokio::test]
    async fn only_the_answer_to_the_own_request_counts() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let answering = tokio::spawn(async move {
            let mut buffer = [0; 64];
            let (length, client) = server.recv_from(&mut buffer).await.unwrap();
            let timestamp = u64::from_le_bytes(buffer[4..length].try_into().unwrap());
            for datagram in [b"noise".to_vec(), answer(timestamp ^ 1, 9), answer(timestamp, 3)] {
                server.send_to(&datagram, client).await.unwrap();
            }
        });
        let (info, _) = ask(address).await.unwrap().expect("an answer");
        assert_eq!((info.users, info.max_users), (3, 10));
        answering.await.unwrap();
    }

    #[tokio::test]
    async fn the_asking_ends_with_the_listener() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (answers, listener) = async_channel::unbounded();
        let watching = tokio::spawn(watch(("127.0.0.1".into(), server.local_addr().unwrap().port()), answers));
        server.recv_from(&mut [0; 64]).await.unwrap();
        drop(listener);
        tokio::time::timeout(Duration::from_secs(1), watching).await.expect("it must stop").unwrap();
    }

    #[test]
    fn one_lost_answer_changes_nothing() {
        let info = ServerInfo::parse(&answer(1, 3)).unwrap();
        let answered = |ms| Some(ServerStatus::Answered { users: 3, max_users: 10, latency: Duration::from_millis(ms) });
        let mut history = History::default();
        assert_eq!(history.add(Some((info, Duration::from_millis(10)))), answered(10));
        assert_eq!(history.add(None), None);
        assert_eq!(history.add(Some((info, Duration::from_millis(30)))), answered(20));
        assert_eq!(history.add(None), None);
        assert_eq!(history.add(None), Some(ServerStatus::Silent));
        assert_eq!(history.add(None), None, "said once");
        assert_eq!(history.add(Some((info, Duration::from_millis(40)))), answered(40), "the mean starts over");
    }
}
