//! 2.4 GHz links between both keyboard halves and their USB dongle.
//!
//! The dongle always listens and keeps hopping over [`hop::CHANNELS`]. The
//! keyboard sends matrix snapshots in the report envelope. It sends the
//! report again and again, following the dongle over the channels, until the
//! dongle acknowledges it. Every reply tells the keyboard where in the hopping
//! sequence the dongle is, so the next report usually gets through at once.
//!
//! | Frame    | Direction | Plain text                 | Encrypted                     | Tag |
//! |----------|-----------|----------------------------|-------------------------------|-----|
//! | Hello    | keyboard  | type, nonce (8)            |                               | 8   |
//! | Welcome  | dongle    | type, nonce (8)            | [`frame::Status`] (4)         | 8   |
//! | Data     | keyboard  | type, session, counter (4) | [`Report`] (9), [`Battery`] (2) | 8 |
//! | Poll     | keyboard  | type, session, counter (4) |                               | 8   |
//! | Answer   | keyboard  | type, session, counter (4) | [`vial::Message`] (36)        | 8   |
//! | Ack      | dongle    | type, session, counter (4), own counter (4) | [`frame::Status`] (4), whether there is a question (1) | 8 |
//! | Question | dongle    | type, session, counter (4), own counter (4) | [`frame::Status`] (4), [`vial::Message`] (36) | 8 |
//!
//! Polls, Questions and Answers carry [`vial`] messages and [`matrix`] configuration.
//! Right-hand requests use bit 7 of the type for routing and a separate key.
//! A standalone right Hello appends a six-byte receiver address for routing.
//! The right verifies that address in an authenticated Poll before sending keys.
//! If the dongle has no question, it replies to a Poll with an Ack.
//!
//! Both sides share one secret [`Key`]. Hello and Welcome exchange random
//! nonces and the key of the session is derived from them, so nothing recorded
//! earlier can be replayed. Frames of a session are protected by AES-CCM.
//!
//! This crate has no hardware access apart from the optional [`radio`] module,
//! so the whole protocol can be tested on a computer.
#![cfg_attr(not(test), no_std)]

pub mod crypto;
pub mod dongle;
pub mod frame;
pub mod hop;
pub mod keyboard;
pub mod matrix;
#[cfg(feature = "radio")]
pub mod radio;
pub mod report;
pub mod slot;
pub mod vial;

pub use crypto::{Address, Aes128, Key};
pub use dongle::Dongle;
pub use frame::Battery;
pub use keyboard::Keyboard;
pub use report::{Held, Kind, Report};
