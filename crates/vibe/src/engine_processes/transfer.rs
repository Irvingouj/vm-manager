//! Flow control from the operations channel to the consumers of a call's bodies.

use h2::RecvStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};
use vibe_protocol::wire::{Frame, FrameReader, MAX_BODY_CHUNK, Message, Reply, WireBody};

use crate::boundary::{BodyMessage, CallBody};

enum BodyFeed {
    Open(mpsc::Sender<BodyMessage>),
    Discard,
    Ended,
}

#[derive(Debug)]
enum Delivery {
    Sent,
    TimedOut,
    Discarded,
    Malformed,
}

impl BodyFeed {
    /// The caller retains the message while waiting for capacity. A reply
    /// can interrupt that wait at any time without losing the message.
    async fn deliver(&mut self, message: &mut BodyMessage, until: Instant) -> Delivery {
        let last = !matches!(message, BodyMessage::Chunk(_));
        let outcome = match self {
            Self::Ended => return Delivery::Malformed,
            Self::Discard => Delivery::Discarded,
            Self::Open(sender) => match timeout_at(until, sender.reserve()).await {
                Ok(Ok(room)) => {
                    room.send(std::mem::replace(message, BodyMessage::Gone));
                    Delivery::Sent
                }
                Ok(Err(_)) => Delivery::Discarded,
                Err(_) => Delivery::TimedOut,
            },
        };
        if last {
            *self = Self::Ended;
        } else if !matches!(outcome, Delivery::Sent) {
            // Never send anything after a gap in the consumer's stream.
            *self = Self::Discard;
        }
        outcome
    }

    fn wanted(&self) -> bool {
        matches!(self, Self::Open(sender) if !sender.is_closed())
    }
}

/// A frame can start one delivery. Until that delivery settles the next
/// frame waits in the HTTP/2 window. Replies remain independent of it.
enum Reading {
    Next,
    Sending { index: usize, message: BodyMessage },
}

pub(super) struct Bodies {
    source: Option<Source>,
    feeds: Vec<BodyFeed>,
}

pub(super) struct Source {
    stream: RecvStream,
    reader: FrameReader,
    reading: Reading,
}

impl Source {
    pub(super) fn new(stream: RecvStream, reader: FrameReader) -> Self {
        Self {
            stream,
            reader,
            reading: Reading::Next,
        }
    }
}

pub(super) enum Progress {
    More,
    Gone,
    Malformed,
}

pub(super) struct Transfer {
    pub(super) bodies: Bodies,
    pub(super) calls: Vec<CallBody>,
    pub(super) handoffs: JoinSet<Option<Reply>>,
}

impl Transfer {
    /// Each of the bounded set of bodies sends at most one handoff. Joining
    /// these tasks delivers the replies and tells us when every one is in.
    pub(super) fn open(descriptions: Vec<WireBody>, source: Option<Source>) -> Self {
        let mut handoffs = JoinSet::new();
        let mut calls = Vec::with_capacity(descriptions.len());
        let mut feeds = Vec::with_capacity(descriptions.len());
        for (index, body) in descriptions.into_iter().enumerate() {
            let (give, take) = oneshot::channel();
            // One window and the end. A full channel stops the stream.
            let (feed, chunks) = if body.carries_chunks {
                let (sender, chunks) = mpsc::channel(17);
                (BodyFeed::Open(sender), Some(chunks))
            } else {
                (BodyFeed::Ended, None)
            };
            feeds.push(feed);
            calls.push(CallBody {
                description: body.description,
                chunks,
                handoff: Some(give),
            });
            handoffs.spawn(async move {
                take.await
                    .ok()
                    .map(|handoff| Reply::Handoff { index, handoff })
            });
        }
        Self {
            bodies: Bodies { source, feeds },
            calls,
            handoffs,
        }
    }
}

impl Bodies {
    pub(super) fn ended(&self) -> bool {
        self.source.is_none()
    }

    /// After an early answer finish any current delivery and any body that
    /// still has a consumer. Do not drain an unwanted stream.
    pub(super) fn wanted(&self) -> bool {
        self.source.as_ref().is_some_and(|source| {
            matches!(source.reading, Reading::Sending { .. })
                || self.feeds.iter().any(BodyFeed::wanted)
        })
    }

    pub(super) async fn progress(&mut self, deadline: Instant) -> Progress {
        let Some(source) = &mut self.source else {
            return Progress::More;
        };
        match &mut source.reading {
            Reading::Sending { index, message } => {
                let Some(feed) = self.feeds.get_mut(*index) else {
                    return Progress::Malformed;
                };
                match feed.deliver(message, deadline).await {
                    Delivery::Malformed => return Progress::Malformed,
                    Delivery::Sent | Delivery::TimedOut | Delivery::Discarded => {}
                }
                source.reading = Reading::Next;
                Progress::More
            }
            Reading::Next => match source.reader.next(&mut source.stream).await {
                Ok(Some(Message {
                    frame: Frame::Body { index, message },
                    bytes,
                })) => {
                    let Ok(message) = message.join(bytes) else {
                        return Progress::Malformed;
                    };
                    if let BodyMessage::Chunk(bytes) = &message
                        && bytes.len() > MAX_BODY_CHUNK
                    {
                        return Progress::Malformed;
                    }
                    source.reading = Reading::Sending { index, message };
                    Progress::More
                }
                Ok(Some(_)) => Progress::Malformed,
                Ok(None)
                    if self
                        .feeds
                        .iter()
                        .all(|feed| matches!(feed, BodyFeed::Ended)) =>
                {
                    self.source = None;
                    Progress::More
                }
                Ok(None) | Err(_) => Progress::Gone,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BodyFeed, Delivery};
    use bytes::Bytes;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio::time::Instant;
    use vibe_protocol::boundary::BodyMessage;

    /// A body message its consumer does not take within the request's time
    /// ends that body: the consumer reads what it was given before, then
    /// its source gone, and nothing sent after the hole ever reaches it.
    #[tokio::test(start_paused = true)]
    async fn a_message_not_taken_in_time_ends_its_body_for_good() {
        let (sender, mut receiver) = mpsc::channel(1);
        let mut feed = BodyFeed::Open(sender);
        let until = Instant::now() + Duration::from_secs(5);
        let chunk = |text: &'static str| BodyMessage::Chunk(Bytes::from_static(text.as_bytes()));

        // The first fills the consumer's room.
        assert!(matches!(
            feed.deliver(&mut chunk("a"), until).await,
            Delivery::Sent
        ));

        // The second waits until its deadline.
        assert!(matches!(
            feed.deliver(&mut chunk("b"), until).await,
            Delivery::TimedOut
        ));

        // What comes after the hole is read from the stream and dropped.
        assert!(matches!(
            feed.deliver(&mut chunk("c"), until).await,
            Delivery::Discarded
        ));
        assert!(matches!(
            feed.deliver(&mut BodyMessage::End, until).await,
            Delivery::Discarded
        ));

        // The consumer reads the prefix, then its source gone.
        let mut read = Vec::new();
        while let Some(message) = receiver.recv().await {
            read.push(message);
        }
        assert!(
            matches!(read.as_slice(), [BodyMessage::Chunk(bytes)] if bytes.as_ref() == b"a"),
            "{read:?}"
        );
    }
}
