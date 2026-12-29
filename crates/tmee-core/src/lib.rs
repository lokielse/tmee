//! Recording orchestration: session clock, recording session, finalization and crash recovery.

pub mod clock;
pub mod export;
pub mod finalize;
pub mod health;
pub mod live;
pub mod reminder;
pub mod session;
pub mod transcribe;
pub mod voices;

pub use session::{Error, Result};
