//! Tells when a download is complete, from what happens to the names in the folder for them.
use super::inotify::{Event, Inotify, MOVED_FROM, MOVED_TO};
use crate::{util, Post};
use smooth_core::downloads::complete;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub path: String,
    pub bytes: u64,
}

/// Which watch is the present one. Those before it end with the next change they hear of.
static WATCH: AtomicU32 = AtomicU32::new(0);
pub fn stop() {
    WATCH.fetch_add(1, Relaxed);
}
/// Sleeps until a name in the folder changes.
pub fn watch(post: Post<Download>) {
    let me = WATCH.fetch_add(1, Relaxed) + 1;
    let Some(dir) = util::download_dir() else { return };
    let Some(events) = Inotify::new(&dir, MOVED_FROM | MOVED_TO) else { return };
    util::thread("downloads", move || follow(dir, events, me, post));
}

fn follow(dir: PathBuf, mut events: Inotify, me: u32, post: Post<Download>) {
    let mut from = Default::default();
    while let Some(batch) = events.wait() {
        if WATCH.load(Relaxed) != me {
            break;
        }
        for name in completed(&batch, &mut from) {
            let path = dir.join(name);
            if let Ok(m) = path.metadata() {
                post(Download { path: path.to_string_lossy().into_owned(), bytes: m.len() });
            }
        }
    }
}

/// The names that have just become complete downloads. `from` keeps the old half of a rename until the new one comes,
/// which may be in the next batch.
fn completed(batch: &[Event], from: &mut (u32, OsString)) -> Vec<OsString> {
    let mut out = vec![];
    for e in batch {
        if e.mask & MOVED_FROM != 0 {
            *from = (e.cookie, e.name.clone());
        } else if e.mask & MOVED_TO != 0 {
            let (cookie, old) = std::mem::take(from);
            // Another cookie: it came from another folder.
            if cookie == e.cookie && complete(&old.to_string_lossy(), &e.name.to_string_lossy()) {
                out.push(e.name.clone());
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
    }

    #[test]
    fn a_folder_is_followed_until_stopped() {
        let dir = std::env::temp_dir().join(format!("smooth-downloads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let events = Inotify::new(&dir, MOVED_FROM | MOVED_TO).unwrap();
        let (tx, rx) = mpsc::channel();
        let (d, me) = (dir.clone(), WATCH.load(Relaxed));
        util::thread("downloads", move || follow(d, events, me, Arc::new(move |d| drop(tx.send(d)))));
        let download = |name: &str| {
            std::fs::write(dir.join("x.part"), "12345").unwrap();
            std::fs::rename(dir.join("x.part"), dir.join(name)).unwrap();
        };
        download("a.bin");
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got, Download { path: dir.join("a.bin").to_string_lossy().into_owned(), bytes: 5 });
        stop();
        download("b.bin");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Disconnected));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
