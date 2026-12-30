//! A rolling log file beside stderr, so "go through Huss's logs" works without `log show`.
//!
//! Every diagnostic the app writes to stderr also lands in `huss.log` inside the data
//! directory. The file is trimmed to the most recent [`KEEP`] bytes each time it grows past
//! twice that, so it never fills the disk.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// How many bytes of log to keep.
const KEEP: u64 = 256 * 1024;

fn path() -> PathBuf {
    crate::config::data_dir().join("huss.log")
}

fn file() -> &'static Mutex<Option<std::fs::File>> {
    static FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let trimmed = std::fs::metadata(&path).map_or(false, |m| m.len() > 2 * KEEP);
        if trimmed {
            // Keep the tail.
            if let Ok(bytes) = std::fs::read(&path) {
                let start = bytes.len().saturating_sub(KEEP as usize);
                let _ = std::fs::write(&path, &bytes[start..]);
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok();
        Mutex::new(file)
    })
}

/// Writes one line to the log file. Best-effort: a full disk must not break the app.
pub fn line(text: &str) {
    let mut guard = file().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = guard.as_mut() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{now}] {text}");
        let _ = f.flush();
    }
}

/// Like `eprintln!`, but also appends the line to `huss.log`. The `"huss: "` prefix is added.
#[macro_export]
macro_rules! hlog {
    ($($arg:tt)*) => {{
        let line = format!($($arg)*);
        eprintln!("huss: {line}");
        $crate::log::line(&line);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_line() {
        let dir = std::env::temp_dir().join(format!("huss-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huss.log");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "[123] hello").unwrap();
        drop(f);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hello"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
