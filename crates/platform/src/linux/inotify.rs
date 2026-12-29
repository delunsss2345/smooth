//! Watching one folder with the kernel's inotify.
use std::ffi::{c_char, c_int, CString, OsStr, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int;
}
const CLOEXEC: c_int = 0o2_000_000;
pub const CLOSE_WRITE: u32 = 0x8;
pub const MOVED_FROM: u32 = 0x40;
pub const MOVED_TO: u32 = 0x80;
pub const CREATE: u32 = 0x100;
pub const DELETE: u32 = 0x200;
/// The watch is over, for example because the folder is gone.
const IGNORED: u32 = 0x8000;
const ONLYDIR: u32 = 0x0100_0000;

#[derive(Debug, PartialEq)]
pub struct Event {
    pub mask: u32,
    /// The same for the two halves of one rename.
    pub cookie: u32,
    pub name: OsString,
}

pub struct Inotify {
    file: File,
    over: bool,
}

impl Inotify {
    pub fn new(dir: &Path, mask: u32) -> Option<Inotify> {
        let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let fd = unsafe { inotify_init1(CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let added = unsafe { inotify_add_watch(file.as_raw_fd(), path.as_ptr(), mask | ONLYDIR) } >= 0;
        added.then_some(Inotify { file, over: false })
    }
    /// Sleeps until something happens. `None` when nothing ever will.
    pub fn wait(&mut self) -> Option<Vec<Event>> {
        // One event is at most 16 bytes and a name of 256.
        let mut buf = [0u8; 4096];
        while !self.over {
            match self.file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let events = parse(&buf[..n]);
                    self.over = events.iter().any(|e| e.mask & IGNORED != 0);
                    return Some(events);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        None
    }
}

/// Each is: watch, mask, cookie, length of the name, then the name filled up with zeros.
fn parse(mut b: &[u8]) -> Vec<Event> {
    let mut out = vec![];
    while let Some((head, rest)) = b.split_first_chunk::<16>() {
        let word = |at: usize| u32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let Some((name, next)) = rest.split_at_checked(word(12) as usize) else { break };
        let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        out.push(Event { mask: word(4), cookie: word(8), name: OsStr::from_bytes(&name[..end]).into() });
        b = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_kernel_writes_down() {
        let entry = |mask: u32, cookie: u32, name: &[u8]| [&1u32.to_ne_bytes()[..], &mask.to_ne_bytes(), &cookie.to_ne_bytes(), &(name.len() as u32).to_ne_bytes(), name].concat();
        let two = [entry(MOVED_FROM, 7, b"ab\0\0"), entry(MOVED_TO, 7, "ż.pdf\0".as_bytes())].concat();
        let event = |mask, name: &str| Event { mask, cookie: 7, name: name.into() };
        assert_eq!(parse(&two), [event(MOVED_FROM, "ab"), event(MOVED_TO, "ż.pdf")]);
        assert!(parse(&[]).is_empty() && parse(&two[..9]).is_empty());
        assert_eq!(parse(&two[..two.len() - 1]).len(), 1, "cut off in the middle");
    }
}
