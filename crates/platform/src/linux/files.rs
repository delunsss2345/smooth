//! Finding files by walking the folders. Nothing is indexed here.
use super::inotify::{Inotify, CLOSE_WRITE, CREATE, DELETE, MOVED_FROM, MOVED_TO};
use crate::util;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Reports whenever something in a folder is written, renamed or deleted; sleeps in between.
pub fn watch(dir: &Path, post: crate::Post<()>) {
    // Set up before the thread starts, so that nothing from here on is missed.
    let Some(mut events) = Inotify::new(dir, CLOSE_WRITE | CREATE | DELETE | MOVED_FROM | MOVED_TO) else { return };
    util::thread("files-watch", move || {
        while events.wait().is_some() {
            post(());
        }
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    pub path: String,
    pub folder: bool,
}

/// Files and folders under the user's home whose name contains every word of `query`.
pub fn search(query: &str, max: usize) -> crate::Result<Vec<Hit>> {
    let words = words(query);
    let Some(home) = util::home().filter(|_| !words.is_empty()) else { return Ok(vec![]) };
    // Says so when the home folder cannot be read at all.
    std::fs::read_dir(&home)?;
    Ok(find(vec![home], &words, max))
}
/// The same on the other disks that are built in.
pub fn elsewhere(query: &str, max: usize) -> Vec<Hit> {
    let words = words(query);
    let Some(home) = util::home().filter(|_| !words.is_empty()) else { return vec![] };
    let disks = crate::stats::fixed().into_iter().map(|m| m.point).filter(|p| data_disk(p, &home)).collect();
    find(disks, &words, max)
}
/// The program Everything is only there on Windows.
pub fn everything(_query: &str, _max: usize) -> Option<Vec<Hit>> {
    None
}

/// Whether a disk mounted there is for the user's files: not part of the system, and not searched with `home` already.
fn data_disk(point: &Path, home: &Path) -> bool {
    const SYSTEM: [&str; 10] = ["/etc", "/home", "/nix", "/opt", "/root", "/srv", "/sysroot", "/tmp", "/usr", "/var"];
    // Where `/mnt` really is on systems that cannot be written to.
    let system = SYSTEM.iter().any(|s| point.starts_with(s)) && !point.starts_with("/var/mnt");
    point != Path::new("/") && !system && !home.starts_with(point) && !point.starts_with(home)
}

fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Folders that are listed but not looked into, as are the hidden ones, where programs keep what is theirs.
const OF_NO_USE: [&str; 3] = ["node_modules", "__pycache__", "lost+found"];
const DEPTH: usize = 8;
const ENTRIES: usize = 200_000;
const MATCHES: usize = 1000;
const TIME: Duration = Duration::from_millis(1500);

/// Newest first. Level by level, so that what is near the top is found even when a limit ends the walk.
fn find(roots: Vec<PathBuf>, words: &[String], max: usize) -> Vec<Hit> {
    let start = Instant::now();
    let mut queue: VecDeque<(PathBuf, usize)> = roots.into_iter().map(|r| (r, 1)).collect();
    let mut found: Vec<(SystemTime, Hit)> = vec![];
    let mut seen = 0;
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            seen += 1;
            if seen > ENTRIES || found.len() >= MATCHES || start.elapsed() > TIME {
                break 'walk;
            }
            let Ok(kind) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            // Links are not followed, so nothing is walked twice or forever.
            if kind.is_dir() && depth < DEPTH && !name.starts_with('.') && !OF_NO_USE.contains(&name.as_str()) {
                queue.push_back((path.clone(), depth + 1));
            }
            let lower = name.to_lowercase();
            if words.iter().all(|w| lower.contains(w)) {
                let changed = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                let folder = kind.is_dir() || (kind.is_symlink() && path.is_dir());
                found.push((changed, Hit { name, path: path.to_string_lossy().into_owned(), folder }));
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().take(max).map(|f| f.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_what_is_of_use() {
        let dir = std::env::temp_dir().join(format!("smooth-files-{}", std::process::id()));
        for folder in ["Docs/report old", ".cache", "node_modules"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        for file in ["Docs/Old Report.PDF", ".cache/old report", "node_modules/old report", "Docs/report"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        std::os::unix::fs::symlink(&dir, dir.join("Docs/loop")).unwrap();
        let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        std::fs::File::options().write(true).open(dir.join("Docs/Old Report.PDF")).unwrap().set_modified(long_ago).unwrap();
        let hits = find(vec![dir.clone()], &words("REPORT old"), 8);
        assert_eq!(hits.iter().map(|h| (h.name.as_str(), h.folder)).collect::<Vec<_>>(), [("report old", true), ("Old Report.PDF", false)]);
        assert_eq!(find(vec![dir.clone()], &words("report"), 1).len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn other_disks_are_those_for_files() {
        let home = Path::new("/home/me");
        assert!(["/mnt/games", "/run/media/me/x", "/data", "/var/mnt/d"].iter().all(|p| data_disk(Path::new(p), home)));
        assert!(["/", "/home", "/home/me/disk", "/var", "/usr/local"].iter().all(|p| !data_disk(Path::new(p), home)));
    }
}
