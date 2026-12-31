//! What is left of the name Huss had before 1.0, Earshot: its folders move to the new name the
//! first time Huss opens, and the Claude sessions that were started under the old name go on
//! reaching the app until they end.

use crate::hlog;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Variables of the old name, which no new session may inherit.
pub const VARIABLES: [&str; 2] = ["EARSHOT_DIRECTOR", "EARSHOT_SESSION"];
/// The start of every variable of the old name.
pub const PREFIX: &str = "EARSHOT";
/// The tmux options that mark the panes of the director and of its sessions, in a tmux format:
/// the new mark, or else the old one.
pub const DIRECTOR_MARK: &str = "#{?@huss_director,1,#{@earshot_director}}";
pub const SESSION_MARK: &str = "#{?@huss_session,#{@huss_session},#{@earshot_session}}";

/// The files in the data folder that something of the old name may still open, and their names now.
const FILES: [(&str, &str); 3] = [
    ("earshot.lock", "huss.lock"),
    ("earshot.sock", "huss.sock"),
    ("earshot-mcp.json", "huss-mcp.json"),
];
/// How long an Earshot that is just quitting gets.
const PATIENCE: Duration = Duration::from_secs(5);

/// The variable `name`, or the one it was called before; empty without either.
pub fn var(name: &str) -> String {
    std::env::var(name)
        .or_else(|_| std::env::var(name.replacen("HUSS", PREFIX, 1)))
        .unwrap_or_default()
}

/// `parent/huss`, or `parent/earshot` while only that one is there.
pub fn folder(parent: &Path) -> PathBuf {
    let (new, old) = (parent.join("huss"), parent.join("earshot"));
    if !new.exists() && old.exists() {
        old
    } else {
        new
    }
}

/// Moves the folders of the old name to the new one, with a link in the old place. Does nothing
/// once they have moved, or without any. Fails while Earshot itself is still running.
pub fn migrate(data: &Path, settings: &Path) -> Result<(), String> {
    if movable(data) {
        // Holds until the end of this function, so an Earshot opened now waits or gives up.
        let _lock = lock(&data.join("earshot/earshot.lock"))?;
        rename(data)?;
        let new = data.join("huss");
        for (old_name, name) in FILES {
            let (from, to) = (new.join(old_name), new.join(name));
            if from.symlink_metadata().is_ok() && !to.exists() {
                let _ = std::fs::rename(&from, &to);
            }
            let _ = symlink(name, &from);
        }
    }
    if movable(settings) {
        rename(settings)?;
    }
    Ok(())
}

/// Whether `parent` has a folder of the old name and none of the new.
fn movable(parent: &Path) -> bool {
    parent.join("huss").symlink_metadata().is_err() && parent.join("earshot").is_dir()
}

fn rename(parent: &Path) -> Result<(), String> {
    let (old, new) = (parent.join("earshot"), parent.join("huss"));
    std::fs::rename(&old, &new)
        .map_err(|e| format!("could not move {} to {}: {e}", old.display(), new.display()))?;
    if let Err(e) = symlink("huss", &old) {
        hlog!("no link left at {}: {e}", old.display());
    }
    Ok(())
}

/// Takes the lock that a running Earshot holds.
fn lock(path: &Path) -> Result<File, String> {
    let file = File::options()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let until = Instant::now() + PATIENCE;
    // SAFETY: a plain call on a file that is open.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if Instant::now() >= until {
            return Err("Earshot, the older Huss, is still running. Quit it first".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("huss-legacy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("settings")).unwrap();
        dir
    }

    #[test]
    fn the_old_folders_move_once_and_stay_reachable_under_the_old_names() {
        let dir = temp("move");
        let (data, settings) = (dir.join("data"), dir.join("settings"));
        std::fs::create_dir(data.join("earshot")).unwrap();
        std::fs::create_dir(settings.join("earshot")).unwrap();
        std::fs::write(data.join("earshot/memory.json"), "notes").unwrap();
        std::fs::write(settings.join("earshot/config.toml"), "a = 1").unwrap();
        assert_eq!(folder(&data), data.join("earshot"));

        migrate(&data, &settings).unwrap();
        assert_eq!(folder(&data), data.join("huss"));
        assert_eq!(
            std::fs::read_to_string(data.join("huss/memory.json")).unwrap(),
            "notes"
        );
        assert_eq!(
            std::fs::read_to_string(settings.join("huss/config.toml")).unwrap(),
            "a = 1"
        );
        // What a session of the old name opens is what Huss makes.
        std::fs::write(data.join("huss/huss.sock"), "here").unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("earshot/earshot.sock")).unwrap(),
            "here"
        );
        migrate(&data, &settings).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_mac_gets_only_the_new_name() {
        let dir = temp("new");
        let (data, settings) = (dir.join("data"), dir.join("settings"));
        migrate(&data, &settings).unwrap();
        assert_eq!(folder(&data), data.join("huss"));
        assert!(!data.join("earshot").exists() && !data.join("huss").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
