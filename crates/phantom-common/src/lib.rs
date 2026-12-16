//! Shared data model for Phantom macros.
//!
//! The model is deliberately small: a macro is an optional trigger plus at
//! most one recorded input timeline. Trigger *kinds* are only `Hotkey` and
//! `Schedule` (5-field cron); window-aware triggers and text expansion are
//! not part of v1.

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

pub const CONFIG_DIR: &str = "phantom";
pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_NAME_CHARS: usize = 128;
/// Linux KEY_RESERVED; a recorded key event must never carry code 0.
pub const KEY_CODE_RESERVED: u16 = 0;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("macro name is empty")]
    EmptyName,
    #[error("macro name exceeds {MAX_NAME_CHARS} characters")]
    NameTooLong,
    #[error("macro schema version {found} is newer than the supported version {supported}; update Phantom to open it")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("invalid macro schema version {0}")]
    InvalidSchema(u32),
    #[error("invalid id `{0}`")]
    InvalidId(String),
    #[error("invalid key chord `{0}`: {1}")]
    InvalidKeyChord(String, String),
    #[error("invalid cron expression `{0}`: {1}")]
    InvalidCron(String, String),
    #[error("empty recording")]
    EmptyRecording,
    #[error("recording reference has zero events")]
    EmptyRecordingRef,
    #[error("event {index} at {at_us}us is earlier than the previous event")]
    NonMonotonicTimestamp { index: usize, at_us: u64 },
    #[error("event {index} has reserved key code 0")]
    ZeroKeyCode { index: usize },
    #[error("event {index} has a zero scroll delta")]
    ZeroScroll { index: usize },
    #[error("event {index} has a zero relative motion")]
    ZeroMotion { index: usize },
}

pub type Result<T> = std::result::Result<T, ModelError>;

// ---------------------------------------------------------------------------
// IDs (UUIDv7). The string form doubles as the on-disk file stem, so a
// parsed ID can never escape the macros/recordings directory.
// ---------------------------------------------------------------------------

macro_rules! id_type {
    ($name:ident, $label:literal) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            pub fn as_uuid(&self) -> Uuid {
                self.0
            }

            /// File name stem for this ID; always a plain UUID string.
            pub fn file_stem(&self) -> String {
                self.0.to_string()
            }

            pub fn validate(&self) -> Result<()> {
                if self.0.is_nil() {
                    return Err(ModelError::InvalidId(format!(
                        "{} id must not be nil",
                        $label
                    )));
                }
                Ok(())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = ModelError;

            fn from_str(s: &str) -> Result<Self> {
                let uuid =
                    Uuid::parse_str(s.trim()).map_err(|_| ModelError::InvalidId(s.to_string()))?;
                Ok(Self(uuid))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0.to_string())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let s = String::deserialize(deserializer)?;
                s.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

id_type!(MacroId, "macro");
id_type!(RecordingId, "recording");

// ---------------------------------------------------------------------------
// Key chords, e.g. "ctrl+shift+h" (normalized lowercase).
// ---------------------------------------------------------------------------

fn normalize_modifier(token: &str) -> Option<&'static str> {
    match token {
        "ctrl" | "control" => Some("ctrl"),
        "alt" => Some("alt"),
        "shift" => Some("shift"),
        "super" | "win" | "windows" => Some("super"),
        "meta" | "cmd" | "command" => Some("meta"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct KeyChord(String);

impl KeyChord {
    pub fn parse(input: &str) -> Result<Self> {
        let lowered = input.trim().to_lowercase();
        if lowered.is_empty() {
            return Err(ModelError::InvalidKeyChord(
                input.to_string(),
                "empty chord".into(),
            ));
        }
        let tokens: Vec<&str> = lowered.split('+').map(str::trim).collect();
        if tokens.iter().any(|t| t.is_empty()) {
            return Err(ModelError::InvalidKeyChord(
                input.to_string(),
                "empty token in chord".into(),
            ));
        }
        let (key, modifiers) = tokens.split_last().unwrap();
        if normalize_modifier(key).is_some() {
            return Err(ModelError::InvalidKeyChord(
                input.to_string(),
                "chord ends with a modifier; a key is required".into(),
            ));
        }
        if key.contains(char::is_whitespace) {
            return Err(ModelError::InvalidKeyChord(
                input.to_string(),
                "key must be a single token".into(),
            ));
        }
        let mut seen: Vec<&'static str> = Vec::new();
        for token in modifiers {
            let normalized = normalize_modifier(token).ok_or_else(|| {
                ModelError::InvalidKeyChord(
                    input.to_string(),
                    format!("`{token}` is not a modifier (only the last token may be a key)"),
                )
            })?;
            if seen.contains(&normalized) {
                return Err(ModelError::InvalidKeyChord(
                    input.to_string(),
                    format!("duplicate modifier `{normalized}`"),
                ));
            }
            seen.push(normalized);
        }
        let mut normalized = seen.join("+");
        if !normalized.is_empty() {
            normalized.push('+');
        }
        normalized.push_str(key);
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Human-readable form for summaries, e.g. "Ctrl+Shift+H".
    pub fn humanize(&self) -> String {
        self.0
            .split('+')
            .map(|token| match normalize_modifier(token) {
                Some("ctrl") => "Ctrl".to_string(),
                Some("alt") => "Alt".to_string(),
                Some("shift") => "Shift".to_string(),
                Some("super") => "Super".to_string(),
                Some("meta") => "Meta".to_string(),
                Some(_) => token.to_string(),
                None => {
                    let is_function_key = token.len() > 1
                        && token.starts_with('f')
                        && token[1..].chars().all(|c| c.is_ascii_digit());
                    if token.len() == 1 || is_function_key {
                        token.to_uppercase()
                    } else {
                        let mut chars = token.chars();
                        match chars.next() {
                            Some(first) => {
                                first.to_uppercase().collect::<String>() + chars.as_str()
                            }
                            None => token.to_string(),
                        }
                    }
                }
            })
            .collect::<Vec<_>>()
            .join("+")
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.humanize())
    }
}

impl<'de> Deserialize<'de> for KeyChord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// Cron expressions: standard 5-field, local time, minute granularity.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct CronExpr(String);

impl CronExpr {
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.starts_with('@') {
            return Err(ModelError::InvalidCron(
                input.to_string(),
                "shorthand expressions are not supported; use five fields".into(),
            ));
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(ModelError::InvalidCron(
                input.to_string(),
                format!("expected 5 fields, found {}", fields.len()),
            ));
        }
        let normalized = fields.join(" ");
        croner::Cron::from_str(&normalized)
            .map_err(|e| ModelError::InvalidCron(input.to_string(), e.to_string()))?;
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Human-readable English description, e.g. "At 09:00 on Monday through Friday".
    pub fn describe(&self) -> String {
        match croner::Cron::from_str(&self.0) {
            Ok(cron) => cron.describe(),
            Err(_) => self.0.clone(),
        }
    }

    /// Next fire time strictly after `after`, in the same timezone.
    pub fn next_after<Tz: TimeZone>(&self, after: &DateTime<Tz>) -> Option<DateTime<Tz>>
    where
        Tz::Offset: fmt::Display,
    {
        let cron = croner::Cron::from_str(&self.0).ok()?;
        cron.find_next_occurrence(after, false).ok()
    }
}

impl fmt::Display for CronExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl<'de> Deserialize<'de> for CronExpr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// Recorded input timeline.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Side1,
    Side2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    Press,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonAction {
    Press,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PointerMotion {
    Relative { dx: i32, dy: i32 },
    Absolute { x: i32, y: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Key {
        at_us: u64,
        action: KeyAction,
        /// Linux evdev key code (e.g. 30 = KEY_A).
        code: u16,
    },
    PointerMove {
        at_us: u64,
        motion: PointerMotion,
    },
    Button {
        at_us: u64,
        action: ButtonAction,
        button: MouseButton,
    },
    Scroll {
        at_us: u64,
        dx: i32,
        dy: i32,
    },
}

impl InputEvent {
    pub fn at_us(&self) -> u64 {
        match self {
            Self::Key { at_us, .. }
            | Self::PointerMove { at_us, .. }
            | Self::Button { at_us, .. }
            | Self::Scroll { at_us, .. } => *at_us,
        }
    }
}

/// Format a microsecond duration as `MM:SS` (minutes may exceed 59).
pub fn format_duration_us(duration_us: u64) -> String {
    let total_secs = duration_us / 1_000_000;
    format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    pub id: RecordingId,
    /// Delay after the final event, in microseconds.
    pub tail_delay_us: u64,
    pub events: Vec<InputEvent>,
}

impl Recording {
    pub fn new(events: Vec<InputEvent>) -> Self {
        Self {
            id: RecordingId::new(),
            tail_delay_us: 0,
            events,
        }
    }

    pub fn duration_us(&self) -> u64 {
        self.events
            .last()
            .map(|e| e.at_us().saturating_add(self.tail_delay_us))
            .unwrap_or(0)
    }

    pub fn validate(&self) -> Result<()> {
        self.id.validate()?;
        if self.events.is_empty() {
            return Err(ModelError::EmptyRecording);
        }
        let mut previous: Option<u64> = None;
        for (index, event) in self.events.iter().enumerate() {
            let at_us = event.at_us();
            if let Some(prev) = previous {
                if at_us < prev {
                    return Err(ModelError::NonMonotonicTimestamp { index, at_us });
                }
            }
            previous = Some(at_us);
            match event {
                InputEvent::Key { code, .. } if *code == KEY_CODE_RESERVED => {
                    return Err(ModelError::ZeroKeyCode { index });
                }
                InputEvent::Scroll { dx, dy, .. } if *dx == 0 && *dy == 0 => {
                    return Err(ModelError::ZeroScroll { index });
                }
                InputEvent::PointerMove {
                    motion: PointerMotion::Relative { dx, dy },
                    ..
                } if *dx == 0 && *dy == 0 => {
                    return Err(ModelError::ZeroMotion { index });
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Small summary stored in the macro file; the events themselves live in a
/// recording sidecar and are only loaded when testing or running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingRef {
    pub id: RecordingId,
    pub event_count: u32,
    pub duration_us: u64,
}

impl RecordingRef {
    pub fn from_recording(recording: &Recording) -> Self {
        Self {
            id: recording.id,
            event_count: recording.events.len() as u32,
            duration_us: recording.duration_us(),
        }
    }

    pub fn duration_label(&self) -> String {
        format_duration_us(self.duration_us)
    }

    pub fn validate(&self) -> Result<()> {
        self.id.validate()?;
        if self.event_count == 0 {
            return Err(ModelError::EmptyRecordingRef);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Triggers and the macro itself.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    Hotkey { keys: KeyChord },
    Schedule { cron: CronExpr },
}

impl Trigger {
    pub fn summary(&self) -> String {
        match self {
            Self::Hotkey { keys } => keys.humanize(),
            Self::Schedule { cron } => cron.describe(),
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Hotkey { .. } => "Hotkey",
            Self::Schedule { .. } => "Schedule",
        }
    }
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

fn default_enabled() -> bool {
    true
}

fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Macro {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: MacroId,
    pub name: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub trigger: Option<Trigger>,
    pub recording: Option<RecordingRef>,
    #[serde(default = "now_utc")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "now_utc")]
    pub updated_at: DateTime<Utc>,
}

impl Macro {
    pub fn new(name: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            schema_version: SCHEMA_VERSION,
            id: MacroId::new(),
            name: name.into(),
            enabled: true,
            trigger: None,
            recording: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version == 0 {
            return Err(ModelError::InvalidSchema(0));
        }
        if self.schema_version > SCHEMA_VERSION {
            return Err(ModelError::UnsupportedSchema {
                found: self.schema_version,
                supported: SCHEMA_VERSION,
            });
        }
        self.id.validate()?;
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ModelError::EmptyName);
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(ModelError::NameTooLong);
        }
        if let Some(recording) = &self.recording {
            recording.validate()?;
        }
        Ok(())
    }

    /// One-line subtitle for list rows, e.g. "Hotkey · Ctrl+Shift+H · 00:08 recording".
    pub fn row_subtitle(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        match &self.trigger {
            Some(trigger) => {
                parts.push(trigger.kind_label().to_string());
                parts.push(trigger.summary());
            }
            None => parts.push("Manual only".to_string()),
        }
        match &self.recording {
            Some(recording) => parts.push(format!("{} recording", recording.duration_label())),
            None => parts.push("No input recorded".to_string()),
        }
        parts.join(" · ")
    }
}

/// Base configuration directory: `$XDG_CONFIG_HOME/phantom`, falling back to
/// `~/.config/phantom`. A relative `XDG_CONFIG_HOME` is ignored (per spec).
pub fn config_dir() -> std::path::PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let path = std::path::Path::new(&xdg);
        if !xdg.trim().is_empty() && path.is_absolute() {
            return path.join(CONFIG_DIR);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&home).join(".config").join(CONFIG_DIR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_macro() -> Macro {
        let mut m = Macro::new("Hello World");
        m.trigger = Some(Trigger::Hotkey {
            keys: KeyChord::parse("ctrl+shift+h").unwrap(),
        });
        m.recording = Some(RecordingRef {
            id: RecordingId::new(),
            event_count: 142,
            duration_us: 8_000_000,
        });
        m
    }

    #[test]
    fn macro_serde_roundtrip() {
        let m = sample_macro();
        let json = serde_json::to_string(&m).unwrap();
        let back: Macro = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
        back.validate().unwrap();
    }

    #[test]
    fn new_macro_defaults() {
        let m = Macro::new("Cleanup");
        assert_eq!(m.schema_version, SCHEMA_VERSION);
        assert!(m.enabled);
        assert!(m.trigger.is_none());
        assert!(m.recording.is_none());
        m.validate().unwrap();
        // UUIDv7: version nibble is 7.
        assert_eq!(m.id.as_uuid().get_version_num(), 7);
    }

    #[test]
    fn newer_schema_rejected() {
        let mut m = sample_macro();
        m.schema_version = SCHEMA_VERSION + 1;
        let err = m.validate().unwrap_err();
        assert!(matches!(err, ModelError::UnsupportedSchema { .. }), "{err}");
    }

    #[test]
    fn empty_and_long_names_rejected() {
        let mut m = sample_macro();
        m.name = "   ".into();
        assert!(matches!(m.validate(), Err(ModelError::EmptyName)));
        m.name = "x".repeat(MAX_NAME_CHARS + 1);
        assert!(matches!(m.validate(), Err(ModelError::NameTooLong)));
    }

    #[test]
    fn empty_recording_ref_rejected() {
        let mut m = sample_macro();
        m.recording.unwrap().validate().unwrap();
        m.recording = Some(RecordingRef {
            id: RecordingId::new(),
            event_count: 0,
            duration_us: 0,
        });
        assert!(matches!(m.validate(), Err(ModelError::EmptyRecordingRef)));
    }

    #[test]
    fn chord_parsing_and_humanize() {
        assert_eq!(
            KeyChord::parse("Ctrl+Shift+H").unwrap().as_str(),
            "ctrl+shift+h"
        );
        assert_eq!(
            KeyChord::parse("control + alt + f4").unwrap().as_str(),
            "ctrl+alt+f4"
        );
        assert_eq!(KeyChord::parse("f9").unwrap().humanize(), "F9");
        assert_eq!(
            KeyChord::parse("ctrl+shift+h").unwrap().humanize(),
            "Ctrl+Shift+H"
        );
        for bad in ["", "ctrl+", "ctrl+ctrl+a", "a+b", "+a", "ctrl+shift"] {
            assert!(KeyChord::parse(bad).is_err(), "expected rejection: {bad:?}");
        }
    }

    #[test]
    fn cron_five_field_only_and_next() {
        let expr = CronExpr::parse("0 9 * * 1-5").unwrap();
        assert_eq!(expr.as_str(), "0 9 * * 1-5");
        assert!(!expr.describe().is_empty());

        // Monday 2026-12-14 12:00 UTC -> next is Tuesday 09:00 UTC.
        let monday_noon = Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap();
        let next = expr.next_after(&monday_noon).expect("next fire time");
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap());

        for bad in [
            "0 9 * *",         // 4 fields
            "0 0 9 * * * *",   // 7 fields (seconds+year style)
            "0 0 9 * * *",     // 6 fields
            "61 * * * *",      // minute out of range
            "@daily",          // shorthand
            "not a cron expr", // garbage
        ] {
            assert!(CronExpr::parse(bad).is_err(), "expected rejection: {bad:?}");
        }
    }

    #[test]
    fn cron_deserialize_rejects_invalid() {
        let bad = r#""61 * * * *""#;
        assert!(serde_json::from_str::<CronExpr>(bad).is_err());
        let good = r#""0 9 * * 1-5""#;
        assert!(serde_json::from_str::<CronExpr>(good).is_ok());
    }

    #[test]
    fn recording_validation() {
        let good = Recording {
            id: RecordingId::new(),
            tail_delay_us: 500,
            events: vec![
                InputEvent::PointerMove {
                    at_us: 0,
                    motion: PointerMotion::Relative { dx: 5, dy: -2 },
                },
                InputEvent::Key {
                    at_us: 100,
                    action: KeyAction::Press,
                    code: 30,
                },
                InputEvent::Scroll {
                    at_us: 100,
                    dx: 0,
                    dy: 3,
                },
            ],
        };
        good.validate().unwrap();
        assert_eq!(good.duration_us(), 600);
        assert_eq!(RecordingRef::from_recording(&good).event_count, 3);
        assert_eq!(format_duration_us(8_400_000), "00:08");

        let decreasing = Recording {
            events: vec![
                InputEvent::Key {
                    at_us: 100,
                    action: KeyAction::Press,
                    code: 30,
                },
                InputEvent::Key {
                    at_us: 50,
                    action: KeyAction::Release,
                    code: 30,
                },
            ],
            ..good.clone()
        };
        assert!(matches!(
            decreasing.validate(),
            Err(ModelError::NonMonotonicTimestamp { index: 1, .. })
        ));

        let zero_key = Recording {
            events: vec![InputEvent::Key {
                at_us: 0,
                action: KeyAction::Press,
                code: 0,
            }],
            ..good.clone()
        };
        assert!(matches!(
            zero_key.validate(),
            Err(ModelError::ZeroKeyCode { index: 0 })
        ));

        let zero_scroll = Recording {
            events: vec![InputEvent::Scroll {
                at_us: 0,
                dx: 0,
                dy: 0,
            }],
            ..good.clone()
        };
        assert!(matches!(
            zero_scroll.validate(),
            Err(ModelError::ZeroScroll { index: 0 })
        ));

        let zero_motion = Recording {
            events: vec![InputEvent::PointerMove {
                at_us: 0,
                motion: PointerMotion::Relative { dx: 0, dy: 0 },
            }],
            ..good.clone()
        };
        assert!(matches!(
            zero_motion.validate(),
            Err(ModelError::ZeroMotion { index: 0 })
        ));

        // Absolute 0,0 is a legitimate position.
        let absolute_origin = Recording {
            events: vec![InputEvent::PointerMove {
                at_us: 0,
                motion: PointerMotion::Absolute { x: 0, y: 0 },
            }],
            ..good.clone()
        };
        absolute_origin.validate().unwrap();

        let empty = Recording {
            events: vec![],
            ..good
        };
        assert!(matches!(empty.validate(), Err(ModelError::EmptyRecording)));
    }

    #[test]
    fn recording_serde_roundtrip() {
        let recording = Recording {
            id: RecordingId::new(),
            tail_delay_us: 250,
            events: vec![
                InputEvent::Button {
                    at_us: 0,
                    action: ButtonAction::Press,
                    button: MouseButton::Left,
                },
                InputEvent::Button {
                    at_us: 80_000,
                    action: ButtonAction::Release,
                    button: MouseButton::Left,
                },
            ],
        };
        let line = serde_json::to_string(&recording.events[0]).unwrap();
        let back: InputEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(back, recording.events[0]);
    }

    #[test]
    fn id_parse_rejects_traversal() {
        assert!("../evil".parse::<MacroId>().is_err());
        assert!("".parse::<MacroId>().is_err());
        assert!("not-a-uuid".parse::<MacroId>().is_err());
        let id = MacroId::new();
        assert_eq!(id.file_stem(), id.to_string());
        assert_eq!(id.file_stem().parse::<MacroId>().unwrap(), id);
    }

    #[test]
    fn config_dir_honours_absolute_xdg_only() {
        // Single env-touching test; tests in this binary run in parallel, so
        // keep all env mutation here and restore afterwards.
        let old_xdg = std::env::var_os("XDG_CONFIG_HOME");
        let old_home = std::env::var_os("HOME");

        std::env::set_var("XDG_CONFIG_HOME", "/tmp/xdg-test");
        std::env::set_var("HOME", "/home/someone");
        assert_eq!(config_dir(), std::path::Path::new("/tmp/xdg-test/phantom"));

        std::env::set_var("XDG_CONFIG_HOME", "relative/path");
        assert_eq!(
            config_dir(),
            std::path::Path::new("/home/someone/.config/phantom")
        );

        std::env::remove_var("XDG_CONFIG_HOME");
        assert_eq!(
            config_dir(),
            std::path::Path::new("/home/someone/.config/phantom")
        );

        match old_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        match old_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }
}
