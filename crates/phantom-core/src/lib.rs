//! TOML macro store plus JSONL recording sidecars.
//!
//! Layout under the base config directory (`config_dir()`):
//! ```text
//! macros/<macro-id>.toml
//! recordings/<recording-id>.jsonl
//! ```
//! Macro files are small metadata; recording events live in sidecars and are
//! loaded lazily (only when testing/running a macro). Writes are atomic
//! (temp file + rename) and private (`0600` files, `0700` dirs on Unix)
//! because recordings may contain passwords.

use anyhow::{Context, Result};
use chrono::Utc;
use phantom_common::{
    config_dir, InputEvent, Macro, MacroId, Recording, RecordingId, RecordingRef,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

const MACROS_DIRNAME: &str = "macros";
const RECORDINGS_DIRNAME: &str = "recordings";

#[derive(Debug, Clone)]
pub struct LoadError {
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for LoadError {}

#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    pub macros: Vec<Macro>,
    pub errors: Vec<LoadError>,
}

#[derive(Serialize, Deserialize)]
struct RecordingHeader {
    tail_delay_us: u64,
}

pub struct MacroStore {
    dir: PathBuf,
}

impl MacroStore {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir: dir.unwrap_or_else(config_dir),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn macros_dir(&self) -> PathBuf {
        self.dir.join(MACROS_DIRNAME)
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.dir.join(RECORDINGS_DIRNAME)
    }

    pub fn macro_path(&self, id: &MacroId) -> PathBuf {
        self.macros_dir().join(format!("{}.toml", id.file_stem()))
    }

    pub fn recording_path(&self, id: &RecordingId) -> PathBuf {
        self.recordings_dir()
            .join(format!("{}.jsonl", id.file_stem()))
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [self.macros_dir(), self.recordings_dir()] {
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Best effort: recordings may contain credentials.
                let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            }
        }
        Ok(())
    }

    /// Load every macro file. A malformed, invalid, mismatched, or duplicate
    /// file is reported in `errors` and skipped; it never aborts the load.
    pub fn load_all(&self) -> Result<LoadReport> {
        self.ensure()?;
        let mut report = LoadReport::default();
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(self.macros_dir())? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                paths.push(path);
            }
        }
        paths.sort();

        let mut seen: HashSet<MacroId> = HashSet::new();
        for path in paths {
            match self.load_macro_file(&path) {
                Ok(macro_) => {
                    if !seen.insert(macro_.id) {
                        report.errors.push(LoadError {
                            path,
                            message: format!("duplicate macro id {}", macro_.id),
                        });
                        continue;
                    }
                    report.macros.push(macro_);
                }
                Err(message) => report.errors.push(LoadError { path, message }),
            }
        }
        report
            .macros
            .sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(report)
    }

    fn load_macro_file(&self, path: &Path) -> std::result::Result<Macro, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let macro_: Macro = toml::from_str(&text).map_err(|e| e.to_string())?;
        macro_
            .validate()
            .map_err(|e| format!("invalid macro: {e}"))?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if stem != macro_.id.file_stem() {
            return Err(format!(
                "file name `{stem}` does not match macro id `{}`",
                macro_.id
            ));
        }
        Ok(macro_)
    }

    pub fn load(&self, id: &MacroId) -> Result<Option<Macro>> {
        let path = self.macro_path(id);
        if !path.exists() {
            return Ok(None);
        }
        let macro_ = self
            .load_macro_file(&path)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        Ok(Some(macro_))
    }

    /// Validate, refresh `updated_at`, and atomically write the macro file.
    pub fn save(&self, macro_: &mut Macro) -> Result<()> {
        macro_.validate()?;
        macro_.updated_at = Utc::now();
        self.ensure()?;
        let text = toml::to_string_pretty(macro_)?;
        atomic_write(&self.macro_path(&macro_.id), text.as_bytes())
    }

    /// Delete a macro and, if it referenced one, its recording sidecar.
    pub fn remove(&self, id: &MacroId) -> Result<()> {
        let recording_id = self
            .load(id)
            .ok()
            .flatten()
            .and_then(|m| m.recording.map(|r| r.id));
        let path = self.macro_path(id);
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
        if let Some(recording_id) = recording_id {
            self.delete_recording(&recording_id)?;
        }
        Ok(())
    }

    /// Persist an enable/disable toggle. Returns `false` if no such macro.
    pub fn set_enabled(&self, id: &MacroId, enabled: bool) -> Result<bool> {
        match self.load(id)? {
            Some(mut macro_) => {
                macro_.enabled = enabled;
                self.save(&mut macro_)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Write a recording sidecar (JSONL: header line, then one event per
    /// line) and return the reference to store in the macro file.
    pub fn save_recording(&self, recording: &Recording) -> Result<RecordingRef> {
        recording.validate()?;
        self.ensure()?;
        let mut text = String::new();
        text.push_str(&serde_json::to_string(&RecordingHeader {
            tail_delay_us: recording.tail_delay_us,
        })?);
        text.push('\n');
        for event in &recording.events {
            text.push_str(&serde_json::to_string(event)?);
            text.push('\n');
        }
        atomic_write(&self.recording_path(&recording.id), text.as_bytes())?;
        Ok(RecordingRef::from_recording(recording))
    }

    pub fn load_recording(&self, id: &RecordingId) -> Result<Recording> {
        let path = self.recording_path(id);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading recording {}", path.display()))?;
        let mut lines = text.lines();
        let header_line = lines.next().context("recording file is empty")?;
        let header: RecordingHeader =
            serde_json::from_str(header_line).context("parsing recording header")?;
        let mut events = Vec::new();
        for (i, line) in lines.enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let event: InputEvent = serde_json::from_str(line)
                .with_context(|| format!("parsing recording event at line {}", i + 2))?;
            events.push(event);
        }
        let recording = Recording {
            id: *id,
            tail_delay_us: header.tail_delay_us,
            events,
        };
        recording.validate()?;
        Ok(recording)
    }

    pub fn delete_recording(&self, id: &RecordingId) -> Result<()> {
        let path = self.recording_path(id);
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
        Ok(())
    }

    /// Delete recording sidecars not referenced by any loaded macro.
    /// Returns the number deleted. Unparseable file names are left alone.
    ///
    /// Refuses (deletes nothing) when any macro file failed to load: such a
    /// macro may still reference a recording, and deleting it would destroy
    /// the recorded input of a macro that merely has a bad file.
    pub fn cleanup_orphan_recordings(&self) -> Result<usize> {
        self.ensure()?;
        let report = self.load_all()?;
        anyhow::ensure!(
            report.errors.is_empty(),
            "refusing to clean up orphan recordings while {} macro file(s) failed to load: {}",
            report.errors.len(),
            report.errors[0]
        );
        let referenced: HashSet<RecordingId> = report
            .macros
            .iter()
            .filter_map(|m| m.recording.map(|r| r.id))
            .collect();
        let mut deleted = 0;
        for entry in fs::read_dir(self.recordings_dir())? {
            let path = entry?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(stem) => stem,
                None => continue,
            };
            match RecordingId::from_str(stem) {
                Ok(id) if !referenced.contains(&id) => {
                    fs::remove_file(&path)?;
                    deleted += 1;
                }
                _ => {}
            }
        }
        Ok(deleted)
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent directory")?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("path has no file name")?;
    let temp_path = dir.join(format!(".{file_name}.tmp-{}", std::process::id()));

    let write_result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp_path)
            .with_context(|| format!("creating {}", temp_path.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)
            .with_context(|| format!("renaming {} to {}", temp_path.display(), path.display()))?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use phantom_common::{ButtonAction, InputEvent, KeyAction, MouseButton, PointerMotion};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store(tag: &str) -> MacroStore {
        let base = std::env::temp_dir().join(format!(
            "phantom-store-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        MacroStore::new(Some(base))
    }

    fn sample_recording() -> Recording {
        Recording {
            id: RecordingId::new(),
            tail_delay_us: 250,
            events: vec![
                InputEvent::PointerMove {
                    at_us: 0,
                    motion: PointerMotion::Relative { dx: 4, dy: 2 },
                },
                InputEvent::Button {
                    at_us: 10_000,
                    action: ButtonAction::Press,
                    button: MouseButton::Left,
                },
                InputEvent::Key {
                    at_us: 20_000,
                    action: KeyAction::Press,
                    code: 30,
                },
            ],
        }
    }

    fn sample_macro(store: &MacroStore) -> (Macro, Recording) {
        let recording = sample_recording();
        let recording_ref = store.save_recording(&recording).unwrap();
        assert_eq!(recording_ref.event_count, 3);
        assert_eq!(recording_ref.duration_us, 20_250);

        let mut macro_ = Macro::new("Hello");
        macro_.recording = Some(recording_ref);
        (macro_, recording)
    }

    #[test]
    fn macro_and_recording_roundtrip() {
        let store = temp_store("roundtrip");
        let (mut macro_, recording) = sample_macro(&store);
        let created = macro_.created_at;
        macro_.updated_at = created;
        store.save(&mut macro_).unwrap();
        assert!(macro_.updated_at >= created);

        let report = store.load_all().unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.macros.len(), 1);
        assert_eq!(report.macros[0].id, macro_.id);
        assert_eq!(report.macros[0].name, "Hello");

        let loaded_recording = store.load_recording(&recording.id).unwrap();
        assert_eq!(loaded_recording, recording);

        store.remove(&macro_.id).unwrap();
        assert!(store.load_all().unwrap().macros.is_empty());
        assert!(!store.recording_path(&recording.id).exists());
    }

    #[test]
    fn malformed_file_is_isolated() {
        let store = temp_store("isolated");
        let (mut macro_, _) = sample_macro(&store);
        store.save(&mut macro_).unwrap();

        store.ensure().unwrap();
        fs::write(
            store.macros_dir().join("broken.toml"),
            "this is = not valid toml [",
        )
        .unwrap();
        // A well-formed file whose name does not match its id.
        let mut other = Macro::new("Other");
        let stem_path = store.macros_dir().join("some-other-stem.toml");
        fs::write(&stem_path, toml::to_string_pretty(&other).unwrap()).unwrap();
        other.id = MacroId::new(); // silence unused warnings about intent

        let report = store.load_all().unwrap();
        assert_eq!(report.macros.len(), 1);
        assert_eq!(report.macros[0].id, macro_.id);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
    }

    #[test]
    fn newer_schema_file_is_an_error_entry() {
        let store = temp_store("newer");
        let mut macro_ = Macro::new("Future");
        macro_.schema_version = phantom_common::SCHEMA_VERSION + 1;
        store.ensure().unwrap();
        fs::write(
            store.macro_path(&macro_.id),
            toml::to_string_pretty(&macro_).unwrap(),
        )
        .unwrap();

        let report = store.load_all().unwrap();
        assert!(report.macros.is_empty());
        assert_eq!(report.errors.len(), 1);
        assert!(
            report.errors[0].message.contains("newer"),
            "{}",
            report.errors[0]
        );
    }

    #[test]
    fn set_enabled_persists() {
        let store = temp_store("enabled");
        let (mut macro_, _) = sample_macro(&store);
        store.save(&mut macro_).unwrap();

        assert!(store.set_enabled(&macro_.id, false).unwrap());
        assert!(!store.load(&macro_.id).unwrap().unwrap().enabled);

        assert!(!store.set_enabled(&MacroId::new(), true).unwrap());
    }

    #[test]
    fn cleanup_removes_only_unreferenced_recordings() {
        let store = temp_store("cleanup");
        let (mut macro_, recording) = sample_macro(&store);
        store.save(&mut macro_).unwrap();

        let orphan = sample_recording();
        store.save_recording(&orphan).unwrap();
        assert!(store.recording_path(&orphan.id).exists());

        assert_eq!(store.cleanup_orphan_recordings().unwrap(), 1);
        assert!(!store.recording_path(&orphan.id).exists());
        assert!(store.recording_path(&recording.id).exists());
        assert_eq!(store.cleanup_orphan_recordings().unwrap(), 0);
    }

    #[test]
    fn cleanup_refuses_when_a_macro_file_fails_to_load() {
        let store = temp_store("cleanup-refusal");
        let (mut macro_, recording) = sample_macro(&store);
        store.save(&mut macro_).unwrap();
        let orphan = sample_recording();
        store.save_recording(&orphan).unwrap();

        // A broken macro file must block cleanup entirely: its recording
        // reference is unknown, so nothing is provably orphaned.
        store.ensure().unwrap();
        fs::write(store.macros_dir().join("broken.toml"), "not valid [toml").unwrap();

        let err = store.cleanup_orphan_recordings().unwrap_err();
        assert!(format!("{err:#}").contains("refusing"), "{err:#}");
        assert!(store.recording_path(&recording.id).exists());
        assert!(store.recording_path(&orphan.id).exists());
    }

    #[test]
    fn recording_missing_file_is_clear_error() {
        let store = temp_store("missing-rec");
        let err = store.load_recording(&RecordingId::new()).unwrap_err();
        assert!(format!("{err:#}").contains("reading recording"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let store = temp_store("perms");
        let (mut macro_, recording) = sample_macro(&store);
        store.save(&mut macro_).unwrap();

        let macro_mode = fs::metadata(store.macro_path(&macro_.id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let recording_mode = fs::metadata(store.recording_path(&recording.id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = fs::metadata(store.recordings_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(macro_mode, 0o600);
        assert_eq!(recording_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }
}
