//! Chess with another Dwindle on the same network: the messages the two send each other, one
//! JSON message to a line over TCP, and the connection they go over.
//!
//! The one asking connects to the other, which is advertised on the network while its Chess
//! is looking for a game, and sends an invitation saying which side the other plays. The game
//! starts if the other accepts. After that each sends its moves in UCI's notation, and may
//! resign, or offer a draw and answer one; once the game's over, either may offer a rematch,
//! with the sides swapped. An offer that crosses the other side's own on the way is taken as
//! the answer to it, by both. Either going away ends the game.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

/// The longest line either side sends.
const LONGEST: usize = 1024;
/// How long the other side has to say anything after connecting.
const FIRST_WORD: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// An invitation from the device named `from`, for the one asked to play `you`: `"white"`
    /// or `"black"`.
    Invite { from: String, you: String },
    Accept,
    Decline,
    Move { uci: String },
    Resign,
    OfferDraw,
    AcceptDraw,
    DeclineDraw,
    OfferRematch,
    AcceptRematch,
    DeclineRematch,
}

/// A connection to the other Dwindle, shared by the tasks waiting on it.
#[derive(Clone)]
pub struct Link {
    reader: Arc<Mutex<BufReader<OwnedReadHalf>>>,
    writer: Arc<Mutex<OwnedWriteHalf>>,
}

impl Link {
    fn new(stream: TcpStream) -> Link {
        let _ = stream.set_nodelay(true);
        let (read, write) = stream.into_split();
        Link { reader: Arc::new(Mutex::new(BufReader::new(read))), writer: Arc::new(Mutex::new(write)) }
    }

    pub async fn connect(to: SocketAddr) -> io::Result<Link> {
        let stream = tokio::time::timeout(FIRST_WORD, TcpStream::connect(to)).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        Ok(Link::new(stream))
    }

    pub async fn send(&self, message: &Message) -> io::Result<()> {
        let mut line = serde_json::to_vec(message).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(&line).await?;
        writer.flush().await
    }

    /// The next message, or `None` once the other side has gone.
    pub async fn receive(&self) -> io::Result<Option<Message>> {
        let mut reader = self.reader.lock().await;
        let mut line = Vec::new();
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(None);
            }
            let (taken, done) = match available.iter().position(|&b| b == b'\n') {
                Some(end) => (end + 1, true),
                None => (available.len(), false),
            };
            line.extend_from_slice(&available[..taken]);
            reader.consume(taken);
            if line.len() > LONGEST {
                return Err(io::Error::other("the other Dwindle sent a line too long to be chess"));
            }
            if done {
                return serde_json::from_slice(&line).map(Some).map_err(io::Error::other);
            }
        }
    }

    /// Lets the other side know this one's done, whoever else holds the link.
    pub async fn close(&self) {
        let _ = self.writer.lock().await.shutdown().await;
    }
}

/// Where invitations come in.
#[derive(Clone)]
pub struct Listener(Arc<TcpListener>);

impl Listener {
    pub async fn open() -> io::Result<Listener> {
        Ok(Listener(Arc::new(TcpListener::bind(("0.0.0.0", 0)).await?)))
    }

    pub fn port(&self) -> u16 {
        self.0.local_addr().map_or(0, |a| a.port())
    }

    /// The next invitation: the link it came on, who sent it, and which side it's for. A
    /// connection that doesn't start with one is dropped.
    pub async fn invitation(&self) -> io::Result<(Link, String, String)> {
        loop {
            let (stream, _) = self.0.accept().await?;
            let link = Link::new(stream);
            if let Ok(Ok(Some(Message::Invite { from, you }))) = tokio::time::timeout(FIRST_WORD, link.receive()).await {
                return Ok((link, from, you));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_invitation_an_answer_and_a_move_go_across() {
        let listener = Listener::open().await.unwrap();
        let port = listener.port();
        let waiting = tokio::spawn(async move { listener.invitation().await.unwrap() });
        let asking = Link::connect(([127, 0, 0, 1], port).into()).await.unwrap();
        asking.send(&Message::Invite { from: "dwindle".into(), you: "black".into() }).await.unwrap();
        let (asked, from, you) = waiting.await.unwrap();
        assert_eq!((from.as_str(), you.as_str()), ("dwindle", "black"));
        asked.send(&Message::Accept).await.unwrap();
        assert_eq!(asking.receive().await.unwrap(), Some(Message::Accept));
        asking.send(&Message::Move { uci: "e2e4".into() }).await.unwrap();
        assert_eq!(asked.receive().await.unwrap(), Some(Message::Move { uci: "e2e4".into() }));
        asking.close().await;
        assert_eq!(asked.receive().await.unwrap(), None, "the other side went away");
    }

    #[test]
    fn messages_are_one_json_object_each() {
        assert_eq!(serde_json::to_string(&Message::Move { uci: "e7e8q".into() }).unwrap(), r#"{"type":"move","uci":"e7e8q"}"#);
        assert_eq!(serde_json::to_string(&Message::OfferDraw).unwrap(), r#"{"type":"offer_draw"}"#);
    }
}
