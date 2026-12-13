//! What the program and an Application's engine process say to each other,
//! and nothing else (ADR 0024): the request boundary ([`boundary`]: the
//! traits `Engine` and `Program` and the messages between them), its wire
//! over two HTTP/2 channels on any byte stream ([`wire`]: frames, exchanges,
//! windows, the protocol's version), and the few values those name: a JSON
//! value of no fixed shape ([`open`]), a closed set of words (`words!`), an
//! Application's name ([`application_name`]), a Job's name ([`identifier`]), a User's id ([`user`]) and a
//! task with an owner ([`task`]).
//!
//! It depends on no other crate of ours: the program (`vibe`) and the engine
//! (`vibe-engine`) both depend on it, and a third party could speak the
//! protocol with it alone.

#[macro_use]
mod words;

pub mod application_name;
pub mod boundary;
pub mod identifier;
pub mod job;
pub mod open;
pub mod task;
pub mod user;
pub mod wire;
