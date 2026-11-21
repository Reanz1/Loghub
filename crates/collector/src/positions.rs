//! Per-source resume positions, so a restart neither drops nor repeats lines.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Last emitted timestamp for a source and how many lines carried it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    ts_ns: i64,
    count_at_ts: u32,
}

/// Resume positions per source key, stored as JSON.
///
/// A line is emitted when it is newer than the saved mark. At the saved
/// timestamp, the first `count_at_ts` lines are taken as already sent.
#[derive(Debug, Default)]
pub struct Positions {
    marks: HashMap<String, Mark>,
    /// Lines seen at one timestamp in this run, per key (not persisted).
    seen: HashMap<String, (i64, u32)>,
}

impl Positions {
    /// Load from `path`. A missing file gives empty positions; an unreadable
    /// or corrupt one is logged and also gives empty positions.
    pub fn load(path: &Path) -> Self {
        let marks = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), error = %e, "positions file corrupt; starting fresh");
                HashMap::new()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cannot read positions file; starting fresh");
                HashMap::new()
            }
        };
        Positions {
            marks,
            seen: HashMap::new(),
        }
    }

    /// Whether a line of `key` at `ts_ns` is new; records it if so.
    pub fn should_emit(&mut self, key: &str, ts_ns: i64) -> bool {
        let seen = self.seen.entry(key.to_owned()).or_insert((ts_ns, 0));
        if seen.0 != ts_ns {
            *seen = (ts_ns, 0);
        }
        seen.1 += 1;
        let nth = seen.1;
        match self.marks.get_mut(key) {
            Some(m) if ts_ns < m.ts_ns => false,
            Some(m) if ts_ns == m.ts_ns => {
                if nth <= m.count_at_ts {
                    return false;
                }
                m.count_at_ts = nth;
                true
            }
            _ => {
                self.marks.insert(
                    key.to_owned(),
                    Mark {
                        ts_ns,
                        count_at_ts: nth,
                    },
                );
                true
            }
        }
    }

    /// Timestamp of the last line emitted for `key`.
    pub fn last_ts(&self, key: &str) -> Option<i64> {
        self.marks.get(key).map(|m| m.ts_ns)
    }

    /// Write to `path` atomically: a temp file beside it, then rename.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut tmp = PathBuf::from(path);
        tmp.as_mut_os_string().push(".tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(&self.marks)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("loghub-pos-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn positions_resume_without_dupes() {
        let dir = tmp_dir("resume");
        let path = dir.join("positions.json");
        let mut p = Positions::default();
        assert!(p.should_emit("k", 100));
        assert!(p.should_emit("k", 100));
        p.save(&path).unwrap();

        let mut p = Positions::load(&path);
        assert!(!p.should_emit("k", 99));
        assert!(!p.should_emit("k", 100));
        assert!(!p.should_emit("k", 100));
        assert!(p.should_emit("k", 100));
        assert!(p.should_emit("k", 101));
        assert!(p.should_emit("other", 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn position_survives_second_save_and_reload() {
        let dir = tmp_dir("again");
        let path = dir.join("positions.json");
        let mut p = Positions::default();
        assert!(p.should_emit("k", 100));
        p.save(&path).unwrap();
        let mut p = Positions::load(&path);
        assert!(!p.should_emit("k", 100));
        assert!(p.should_emit("k", 100));
        p.save(&path).unwrap();
        let mut p = Positions::load(&path);
        assert!(!p.should_emit("k", 100));
        assert!(!p.should_emit("k", 100));
        assert!(p.should_emit("k", 100));
        assert_eq!(p.last_ts("k"), Some(100));
        assert!(!dir.join("positions.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_or_corrupt_file_loads_empty() {
        let dir = tmp_dir("corrupt");
        let path = dir.join("positions.json");
        assert_eq!(Positions::load(&path).last_ts("k"), None);
        std::fs::write(&path, b"not json").unwrap();
        let mut p = Positions::load(&path);
        assert!(p.should_emit("k", 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
