//! Open windows: which there are, and what can be done with them. The running `Desktop` does the work.
use super::desktop;
use crate::Post;

#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    /// The app's own id if it has one.
    pub aumid: String,
    pub exe: String,
    pub pid: u32,
    pub minimized: bool,
    pub monitor: isize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Something appeared, disappeared, moved between desktops, was dropped somewhere or minimised.
    List,
    /// Another process took the foreground.
    Foreground,
    /// The window in front moved or changed size; only with `FOLLOW`.
    Moved,
    /// A taskbar window of Explorer was shown.
    Taskbar,
    /// A banner of Windows was put away.
    Banner,
    /// A window like the one Windows shows the volume in; which one.
    Bubble(isize),
}

pub fn activate(h: isize) {
    desktop::current().activate(h);
}
pub fn minimize(h: isize) {
    desktop::current().minimize(h);
}
pub fn close(h: isize) {
    desktop::current().close(h);
}
pub fn watch(post: Post<Change>) {
    desktop::current().watch(post);
}
