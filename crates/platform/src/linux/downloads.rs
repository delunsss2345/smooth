//! Tells when a download is complete, from what happens to the names in the folder for them.
use super::inotify::{Event, Inotify, ISDIR, MOVED_FROM, MOVED_TO, OVERFLOW};
use crate::{util, Post};
use smooth_core::downloads::complete;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub path: String,
    pub bytes: u64,
}

/// Dropping the writer wakes the old watcher even if the folder stays idle.
static WATCH: Mutex<Option<UnixStream>> = Mutex::new(None);
pub fn stop() {
    WATCH.lock().unwrap().take();
}
/// Sleeps until a name in the folder changes, or the watch is stopped.
pub fn watch(post: Post<Download>) {
    watch_dir(util::download_dir(), post);
}

fn watch_dir(dir: Option<PathBuf>, post: Post<Download>) {
    let mut watch = WATCH.lock().unwrap();
    watch.take();
    let Some(dir) = dir else { return };
    let Some(events) = Inotify::new(&dir, MOVED_FROM | MOVED_TO) else { return };
    let Ok((writer, reader)) = UnixStream::pair() else { return };
    *watch = Some(writer);
    util::thread("downloads", move || follow(dir, events, reader, post));
}

fn follow(dir: PathBuf, mut events: Inotify, stop: UnixStream, post: Post<Download>) {
    let mut from = VecDeque::new();
    while let Some(batch) = events.wait_until_stopped(&stop) {
        for name in completed(&batch, &mut from) {
            let path = dir.join(name);
            if let Ok(m) = path.metadata() {
                if m.is_file() {
                    post(Download { path: path.to_string_lossy().into_owned(), bytes: m.len() });
                }
            }
        }
    }
}

/// The names that have just become complete downloads. A move's two halves may be separated by
/// other events, or fall in different batches. Keep a bounded list since moves out have no second half.
fn completed(batch: &[Event], from: &mut VecDeque<(u32, OsString)>) -> Vec<OsString> {
    const MOST: usize = 256;
    let mut out = vec![];
    for e in batch {
        if e.mask & OVERFLOW != 0 {
            from.clear();
        } else if e.cookie == 0 || e.mask & ISDIR != 0 {
            continue;
        } else if e.mask & MOVED_FROM != 0 {
            from.retain(|(cookie, _)| *cookie != e.cookie);
            if from.len() == MOST {
                from.pop_front();
            }
            from.push_back((e.cookie, e.name.clone()));
        } else if e.mask & MOVED_TO != 0 {
            if let Some(i) = from.iter().position(|(cookie, _)| *cookie == e.cookie) {
                if let Some((_, old)) = from.remove(i) {
                    if complete(&old.to_string_lossy(), &e.name.to_string_lossy()) {
                        out.push(e.name.clone());
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    #[test]
    fn the_two_halves_of_a_rename_belong_together() {
        let e = |mask, cookie, name: &str| Event { mask, cookie, name: name.into() };
        let mut from = Default::default();
        assert!(completed(&[e(MOVED_FROM, 1, "a.pdf.part")], &mut from).is_empty());
        assert_eq!(completed(&[e(MOVED_TO, 1, "a.pdf")], &mut from), ["a.pdf"]);
        assert!(completed(&[e(MOVED_FROM, 2, "b.part"), e(MOVED_TO, 3, "c.pdf")], &mut from).is_empty());
        assert!(completed(&[e(MOVED_TO, 4, "d.pdf")], &mut from).is_empty(), "moved in");
        // Concurrent renames, including a move out or into the watched directory.
        assert!(completed(&[e(MOVED_FROM, 5, "one.part"), e(MOVED_FROM, 6, "two.crdownload")], &mut from).is_empty());
        assert_eq!(completed(&[e(MOVED_TO, 5, "one.pdf"), e(MOVED_TO, 6, "two.pdf")], &mut from), ["one.pdf", "two.pdf"]);
        // Overflow loses events, so it also invalidates outstanding correlations.
        completed(&[e(MOVED_FROM, 7, "lost.part"), e(OVERFLOW, 0, "")], &mut from);
        assert!(completed(&[e(MOVED_TO, 7, "lost.pdf")], &mut from).is_empty());
        assert!(completed(&[e(MOVED_FROM | ISDIR, 8, "folder.part"), e(MOVED_TO | ISDIR, 8, "folder")], &mut from).is_empty());
        assert!(completed(&[e(MOVED_FROM, 0, "unknown.part"), e(MOVED_TO, 0, "unknown.pdf")], &mut from).is_empty());
        for cookie in 10..1000 {
            completed(&[e(MOVED_FROM, cookie, "moved-out.part")], &mut from);
        }
        assert_eq!(from.len(), 256);
        assert!(completed(&[e(MOVED_TO, 10, "stale.pdf")], &mut from).is_empty());
        assert_eq!(completed(&[e(MOVED_TO, 999, "last.pdf")], &mut from), ["last.pdf"]);
    }

    #[test]
    fn a_folder_is_followed_until_stopped() {
        let dir = std::env::temp_dir().join(format!("smooth-downloads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        watch_dir(Some(dir.clone()), Arc::new(move |d| drop(tx.send(d))));
        let download = |name: &str| {
            std::fs::write(dir.join("x.part"), "12345").unwrap();
            std::fs::rename(dir.join("x.part"), dir.join(name)).unwrap();
        };
        download("a.bin");
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got, Download { path: dir.join("a.bin").to_string_lossy().into_owned(), bytes: 5 });
        // Replacing an idle watch also releases it without a filesystem change.
        let (tx2, rx2) = mpsc::channel();
        watch_dir(Some(dir.clone()), Arc::new(move |d| drop(tx2.send(d))));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Err(mpsc::RecvTimeoutError::Disconnected));
        download("b.bin");
        assert_eq!(rx2.recv_timeout(Duration::from_secs(5)).unwrap().bytes, 5);
        stop();
        // A stopped watcher must release its thread and fd even if the folder stays quiet.
        let stopped = rx2.recv_timeout(Duration::from_secs(1));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(stopped, Err(mpsc::RecvTimeoutError::Disconnected));
    }
}
