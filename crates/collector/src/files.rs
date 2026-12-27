//! Follows the OS update logs (`/var/log/*-updates.log`, written by the
//! owner's cron jobs, e.g. `alpine-updates.log`) as file sources. Each file
//! becomes one box on the dashboard.
//!
//! Polling, not inotify: the files change a few times a day. Read offsets
//! are kept in `files.json` in the state dir, so a restart neither repeats
//! nor drops lines. A rotated or truncated file is read from its start.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use loghub_proto::{Level, LogLine, SourceInfo, SourceKind, SourceState, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::docker::SourceEvent;
use crate::level;
use crate::line::sanitize;

/// Where the update logs live.
pub const UPDATES_DIR: &str = "/var/log";
const SUFFIX: &str = "-updates.log";
const POLL: Duration = Duration::from_secs(2);
const RESCAN_EVERY: u32 = 15; // polls, so 30 s
/// A file seen for the first time is read from at most this far before its end.
const BACKLOG_BYTES: u64 = 64 * 1024;
/// Read at most this much per file per poll; the rest comes next poll.
const READ_CAP: usize = 256 * 1024;

/// Where reading stopped: the file's identity and the byte after the last
/// complete line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    dev: u64,
    ino: u64,
    offset: u64,
}

#[derive(Debug)]
struct Follower {
    path: PathBuf,
    name: String,
    error: Option<String>,
}

/// The update logs of one directory and how far each was read.
#[derive(Debug)]
pub struct UpdateLogs {
    dir: PathBuf,
    state_path: PathBuf,
    followers: BTreeMap<String, Follower>,
    marks: HashMap<String, Mark>,
}

/// Whether the collector may read `dir` under its `allow` list.
pub fn allowed(allow: &[PathBuf], dir: &Path) -> bool {
    allow.iter().any(|a| dir.starts_with(a))
}

/// "alpine-updates.log" -> "alpine updates".
pub fn source_name(file_name: &str) -> Option<String> {
    let os = file_name.strip_suffix(SUFFIX)?;
    (!os.is_empty()).then(|| format!("{os} updates"))
}

/// Why `dir` cannot be listed, or `None` when it can. A container without
/// the `/var/log` mount has no such directory at all, which would otherwise
/// look like a host with no update logs yet.
pub fn dir_problem(dir: &Path) -> Option<String> {
    match std::fs::read_dir(dir) {
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(format!(
            "{} not found: in a container, mount it with `- /var/log:/var/log:ro`",
            dir.display()
        )),
        Err(e) => Some(format!("cannot list {}: {}", dir.display(), reason(&e))),
    }
}

/// Update logs in `dir`, sorted by path. Rotated copies such as
/// `alpine-updates.log.1` do not match.
pub fn scan(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().and_then(source_name).is_some())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found
}

/// Package managers mark problems in ways the generic detector misses on
/// purpose (it ignores a bare lowercase "error" in prose): apt's `E: ` and
/// `W: `, dpkg's `dpkg: error processing ...`, and the `error:` / `Error:` /
/// `warning:` prefixes of dnf, pacman and apk.
fn line_level(text: &str) -> Level {
    let t = text.trim_start();
    let starts = |p: &str| t.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
    if t.starts_with("E: ")
        || starts("error:")
        || starts("dpkg: error")
        || starts("errors were encountered while processing")
    {
        Level::Error
    } else if t.starts_with("W: ") || starts("warning:") {
        Level::Warn
    } else {
        level::detect(text)
    }
}

fn ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn key_of(path: &Path) -> String {
    format!("file:{}", path.display())
}

impl UpdateLogs {
    pub fn new(dir: PathBuf, state_path: PathBuf) -> Self {
        let marks = std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        UpdateLogs {
            dir,
            state_path,
            followers: BTreeMap::new(),
            marks,
        }
    }

    /// Picks up new files and forgets deleted ones. True if the list changed.
    pub fn rescan(&mut self) -> bool {
        let found = scan(&self.dir);
        let keys: Vec<String> = found.iter().map(|p| key_of(p)).collect();
        let before = self.followers.len();
        self.followers.retain(|k, _| keys.contains(k));
        let mut changed = self.followers.len() != before;
        for (path, key) in found.into_iter().zip(keys) {
            if self.followers.contains_key(&key) {
                continue;
            }
            // `scan` keeps only names `source_name` accepts.
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(source_name)
            else {
                continue;
            };
            self.followers.insert(
                key,
                Follower {
                    path,
                    name,
                    error: None,
                },
            );
            changed = true;
        }
        changed
    }

    pub fn sources(&self) -> Vec<SourceInfo> {
        self.followers
            .iter()
            .map(|(key, f)| SourceInfo {
                key: key.clone(),
                name: f.name.clone(),
                kind: SourceKind::File,
                stack: None,
                logs_available: f.error.is_none(),
                unavailable_reason: f.error.clone(),
                state: SourceState::Running,
                image: None,
            })
            .collect()
    }

    /// Reads what was appended since the last poll. Returns the new lines
    /// and whether a file became readable or unreadable.
    pub fn poll(&mut self, now: SystemTime) -> (Vec<LogLine>, bool) {
        let mut lines = Vec::new();
        let mut availability_changed = false;
        let mut marks_changed = false;
        for (key, f) in &mut self.followers {
            let mark = self.marks.get(key).copied();
            let result = read_new(&f.path, key, mark, now, &mut lines);
            let error = match result {
                Ok(m) => {
                    if mark != Some(m) {
                        self.marks.insert(key.clone(), m);
                        marks_changed = true;
                    }
                    None
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => None, // rescan drops it
                Err(e) => Some(format!("cannot read {}: {}", f.path.display(), reason(&e))),
            };
            if error != f.error {
                if let Some(msg) = &error {
                    tracing::warn!(file = %f.path.display(), "{msg}");
                }
                f.error = error;
                availability_changed = true;
            }
        }
        if marks_changed {
            self.save();
        }
        (lines, availability_changed)
    }

    fn save(&self) {
        let tmp = self.state_path.with_extension("json.tmp");
        let res = serde_json::to_vec(&self.marks)
            .map_err(io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &self.state_path));
        if let Err(e) = res {
            tracing::warn!(path = %self.state_path.display(), error = %e, "cannot save file positions");
        }
    }
}

fn reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

/// Appends the complete lines written after `mark` to `out`; returns the
/// new mark.
fn read_new(
    path: &Path,
    key: &str,
    mark: Option<Mark>,
    now: SystemTime,
    out: &mut Vec<LogLine>,
) -> io::Result<Mark> {
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    let (dev, ino, len) = (meta.dev(), meta.ino(), meta.len());
    // First sight: only the recent end, stamped with the file's mtime (the
    // lines are from the last update run, not from now).
    let (start, backlog) = match mark {
        Some(m) if m.dev == dev && m.ino == ino && m.offset <= len => (m.offset, false),
        Some(_) => (0, false), // rotated or truncated
        None => (len.saturating_sub(BACKLOG_BYTES), true),
    };
    if start == len {
        return Ok(Mark {
            dev,
            ino,
            offset: len,
        });
    }
    file.seek(SeekFrom::Start(start))?;
    let mut data = Vec::with_capacity(READ_CAP.min((len - start) as usize));
    file.by_ref().take(READ_CAP as u64).read_to_end(&mut data)?;

    let mut begin = 0;
    if backlog && start > 0 {
        // Started mid-file: skip the cut-off first line.
        match data.iter().position(|&c| c == b'\n') {
            Some(p) => begin = p + 1,
            None => {
                return Ok(Mark {
                    dev,
                    ino,
                    offset: start,
                });
            }
        }
    }
    // Only complete lines; an unfinished last line is read again next time,
    // unless it alone fills the whole read (then it is cut and sent).
    let end = match data[begin..].iter().rposition(|&c| c == b'\n') {
        Some(p) => begin + p + 1,
        None if data.len() == READ_CAP => data.len(),
        None => begin,
    };
    let ts_ms = if backlog {
        meta.modified().map(ms).unwrap_or_else(|_| ms(now))
    } else {
        ms(now)
    };
    for raw in data[begin..end].split(|&c| c == b'\n') {
        let text = sanitize(raw);
        if text.trim().is_empty() {
            continue;
        }
        out.push(LogLine {
            source: key.to_string(),
            ts_ms,
            level: line_level(&text),
            stream: Stream::File,
            text,
        });
    }
    Ok(Mark {
        dev,
        ino,
        offset: start + end as u64,
    })
}

/// Follows the update logs in `dir` until the receiver closes.
pub async fn run(dir: PathBuf, state_path: PathBuf, tx: mpsc::Sender<SourceEvent>) {
    let mut logs = UpdateLogs::new(dir, state_path);
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut n: u32 = 0;
    let mut problem: Option<String> = None;
    loop {
        tick.tick().await;
        let mut changed = false;
        if n.is_multiple_of(RESCAN_EVERY) {
            let now = dir_problem(&logs.dir);
            if now != problem {
                match &now {
                    Some(p) => tracing::warn!("update logs not read: {p}"),
                    None if n > 0 => {
                        tracing::info!(dir = %logs.dir.display(), "update log directory is readable again")
                    }
                    None => {}
                }
                problem = now;
            }
            changed = logs.rescan();
            if n == 0 && !logs.followers.is_empty() {
                tracing::info!(count = logs.followers.len(), "following update logs");
            }
        }
        n = n.wrapping_add(1);
        let (lines, availability) = logs.poll(SystemTime::now());
        // Sources first, so the hub knows a box before its lines arrive.
        if (changed || availability) && tx.send(SourceEvent::Files(logs.sources())).await.is_err() {
            return;
        }
        for line in lines {
            if tx.send(SourceEvent::Line(line)).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh directory with a log dir and a state file path.
    fn dirs() -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "loghub-files-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("log")).unwrap();
        (base.join("log"), base.join("files.json"))
    }

    fn append(path: &Path, s: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    fn texts(lines: &[LogLine]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn package_manager_problems_are_levelled() {
        for e in [
            "E: Unable to locate package foo",
            "dpkg: error processing package libfoo (--configure):",
            "Errors were encountered while processing:",
            "Error: Failed to download metadata for repo 'fedora'",
            "error: failed to commit transaction (conflicting files)",
            "ERROR: unable to select packages:",
        ] {
            assert_eq!(line_level(e), Level::Error, "{e}");
        }
        for w in [
            "W: Some index files failed to download",
            "warning: config file changed",
        ] {
            assert_eq!(line_level(w), Level::Warn, "{w}");
        }
        assert_ne!(line_level("Setting up libfoo (1.2-3) ..."), Level::Error);
        assert_ne!(
            line_level("no error handling changes in this release"),
            Level::Error
        );
    }

    #[test]
    fn names_and_matches() {
        assert_eq!(
            source_name("alpine-updates.log").as_deref(),
            Some("alpine updates")
        );
        assert_eq!(source_name("-updates.log"), None);
        assert_eq!(source_name("alpine-updates.log.1"), None);
        assert_eq!(source_name("syslog"), None);
        let (dir, _) = dirs();
        append(&dir.join("alpine-updates.log"), "x\n");
        append(&dir.join("alpine-updates.log.1"), "x\n");
        append(&dir.join("syslog"), "x\n");
        std::fs::create_dir(dir.join("dir-updates.log")).unwrap();
        assert_eq!(scan(&dir), vec![dir.join("alpine-updates.log")]);
    }

    #[test]
    fn missing_dir_names_the_mount() {
        let (dir, _) = dirs();
        assert_eq!(dir_problem(&dir), None);
        let gone = dir.join("nope");
        let p = dir_problem(&gone).unwrap();
        assert!(p.contains("not found"), "{p}");
        assert!(p.contains("/var/log:/var/log:ro"), "{p}");
    }

    #[test]
    fn allow_list_covers_subdirs() {
        assert!(allowed(&[PathBuf::from("/var/log")], Path::new("/var/log")));
        assert!(allowed(&[PathBuf::from("/var")], Path::new("/var/log")));
        assert!(!allowed(
            &[PathBuf::from("/srv/logs")],
            Path::new("/var/log")
        ));
    }

    #[test]
    fn follows_appends_and_keeps_partial_lines() {
        let (dir, state) = dirs();
        let f = dir.join("debian-updates.log");
        append(&f, "old run\n");
        let mut logs = UpdateLogs::new(dir, state);
        assert!(logs.rescan());
        assert_eq!(logs.sources()[0].name, "debian updates");
        let (l, _) = logs.poll(SystemTime::now());
        assert_eq!(texts(&l), ["old run"]);

        append(&f, "E: Unable to locate package foo\nhalf");
        let (l, _) = logs.poll(SystemTime::now());
        assert_eq!(texts(&l), ["E: Unable to locate package foo"]);
        assert_eq!(l[0].level, Level::Error);
        assert_eq!(l[0].stream, Stream::File);

        append(&f, " done\n");
        let (l, _) = logs.poll(SystemTime::now());
        assert_eq!(texts(&l), ["half done"]);
        let (l, _) = logs.poll(SystemTime::now());
        assert!(l.is_empty());
    }

    #[test]
    fn first_read_takes_only_the_recent_end() {
        let (dir, state) = dirs();
        let f = dir.join("alpine-updates.log");
        let filler = "y".repeat(99) + "\n";
        for _ in 0..1000 {
            append(&f, &filler); // 100 KB, more than BACKLOG_BYTES
        }
        append(&f, "last line\n");
        let mut logs = UpdateLogs::new(dir, state);
        logs.rescan();
        let (l, _) = logs.poll(SystemTime::now());
        assert!(l.len() < 700, "read {} lines", l.len());
        assert!(
            l.iter()
                .all(|x| x.text == "y".repeat(99) || x.text == "last line")
        );
        assert_eq!(l.last().unwrap().text, "last line");
    }

    #[test]
    fn restart_resumes_without_repeats() {
        let (dir, state) = dirs();
        let f = dir.join("alpine-updates.log");
        append(&f, "a\nb\n");
        let mut logs = UpdateLogs::new(dir.clone(), state.clone());
        logs.rescan();
        assert_eq!(texts(&logs.poll(SystemTime::now()).0), ["a", "b"]);

        append(&f, "c\n");
        let mut again = UpdateLogs::new(dir, state);
        again.rescan();
        assert_eq!(texts(&again.poll(SystemTime::now()).0), ["c"]);
    }

    #[test]
    fn truncated_or_replaced_file_is_read_from_the_start() {
        let (dir, state) = dirs();
        let f = dir.join("alpine-updates.log");
        append(&f, "first run, a long line\n");
        let mut logs = UpdateLogs::new(dir.clone(), state);
        logs.rescan();
        logs.poll(SystemTime::now());

        std::fs::write(&f, "new\n").unwrap(); // truncated in place
        assert_eq!(texts(&logs.poll(SystemTime::now()).0), ["new"]);

        std::fs::rename(&f, dir.join("alpine-updates.log.1")).unwrap(); // logrotate
        append(&f, "after rotate\n");
        assert_eq!(texts(&logs.poll(SystemTime::now()).0), ["after rotate"]);
    }

    #[test]
    fn unreadable_file_is_reported_then_recovers() {
        use std::os::unix::fs::PermissionsExt;
        if nix_root() {
            return; // root reads anything
        }
        let (dir, state) = dirs();
        let f = dir.join("alpine-updates.log");
        append(&f, "x\n");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut logs = UpdateLogs::new(dir, state);
        logs.rescan();
        let (_, changed) = logs.poll(SystemTime::now());
        assert!(changed);
        let s = &logs.sources()[0];
        assert!(!s.logs_available);
        assert!(
            s.unavailable_reason
                .as_deref()
                .unwrap()
                .ends_with("permission denied")
        );

        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let (l, changed) = logs.poll(SystemTime::now());
        assert!(changed);
        assert!(logs.sources()[0].logs_available);
        assert_eq!(texts(&l), ["x"]);
    }

    fn nix_root() -> bool {
        std::fs::metadata("/proc/self")
            .map(|m| m.uid() == 0)
            .unwrap_or(false)
    }

    #[test]
    fn deleted_file_leaves_the_list() {
        let (dir, state) = dirs();
        let f = dir.join("alpine-updates.log");
        append(&f, "x\n");
        let mut logs = UpdateLogs::new(dir, state);
        assert!(logs.rescan());
        std::fs::remove_file(&f).unwrap();
        let (_, changed) = logs.poll(SystemTime::now());
        assert!(!changed);
        assert!(logs.rescan());
        assert!(logs.sources().is_empty());
    }
}
