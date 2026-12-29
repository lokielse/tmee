//! Shared types: ids and enums. Depends on no other tmee crate.

pub mod bus;
pub mod clock;
#[cfg(feature = "test-util")]
pub mod fake;
pub use bus::FrameBus;

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(pub String);

        impl $name {
            /// New UUID v7 id.
            pub fn new() -> Self {
                Self(uuid::Uuid::now_v7().to_string())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(uuid::Uuid::parse_str(s)?.to_string()))
            }
        }
    };
}

uuid_id!(FolderId);
uuid_id!(MeetingId);
uuid_id!(TemplateId);
uuid_id!(SummaryId);
uuid_id!(AnswerId);

pub mod live;

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        /// Accepts the snake_case name (what `Serialize` writes, same as the database) and, for
        /// files written by early builds, the Rust variant name.
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $(if s == stringify!($variant) {
                    return Ok(Self::$variant);
                })+
                s.parse().map_err(serde::de::Error::custom)
            }
        }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
        }

        impl FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                match s {
                    $($s => Ok(Self::$variant),)+
                    other => Err(format!("invalid {}: {other}", stringify!($name))),
                }
            }
        }
    };
}

str_enum!(TrackKind { System => "system", Mic => "mic", Screen => "screen" });
str_enum!(MeetingStatus {
    Recording => "recording",
    Finalizing => "finalizing",
    Ready => "ready",
    Recovered => "recovered",
    Failed => "failed",
});
str_enum!(AudioPreset { SystemAndMic => "system_and_mic", MicOnly => "mic_only" });
str_enum!(VideoTargetKind { Display => "display", Window => "window" });

/// One block of captured audio: interleaved f32 samples with a host-clock timestamp.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub track: TrackKind,
    pub host_time_ns: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Arc<[f32]>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_roundtrip() {
        let id = MeetingId::new();
        assert_eq!(id.to_string().parse::<MeetingId>().unwrap(), id);
        assert!("nope".parse::<FolderId>().is_err());
    }

    #[test]
    fn enums_serialize_as_snake_case_like_the_database() {
        assert_eq!(serde_json::to_string(&AudioPreset::SystemAndMic).unwrap(), "\"system_and_mic\"");
        assert_eq!(serde_json::to_string(&AudioPreset::MicOnly).unwrap(), "\"mic_only\"");
        for s in [MeetingStatus::Recording, MeetingStatus::Finalizing, MeetingStatus::Ready, MeetingStatus::Recovered, MeetingStatus::Failed] {
            assert_eq!(serde_json::to_string(&s).unwrap(), format!("\"{}\"", s.as_str()));
        }
        for k in [TrackKind::System, TrackKind::Mic, TrackKind::Screen] {
            assert_eq!(serde_json::to_string(&k).unwrap(), format!("\"{}\"", k.as_str()));
        }
        assert_eq!(serde_json::to_string(&VideoTargetKind::Window).unwrap(), "\"window\"");
        assert_eq!(serde_json::from_str::<AudioPreset>("\"mic_only\"").unwrap(), AudioPreset::MicOnly);
        // Files from early builds used the variant names.
        assert_eq!(serde_json::from_str::<AudioPreset>("\"MicOnly\"").unwrap(), AudioPreset::MicOnly);
        assert!(serde_json::from_str::<AudioPreset>("\"mic only\"").is_err());
    }

    #[test]
    fn enums_roundtrip() {
        for s in [MeetingStatus::Recording, MeetingStatus::Finalizing, MeetingStatus::Ready, MeetingStatus::Recovered, MeetingStatus::Failed] {
            assert_eq!(s.as_str().parse::<MeetingStatus>().unwrap(), s);
        }
    }
}
