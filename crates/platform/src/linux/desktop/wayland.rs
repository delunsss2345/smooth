//! The fallback, for a compositor we cannot talk to yet: no windows, and nothing to do with them.
use super::Desktop;
use crate::wins::{Change, Win};
use crate::Post;

pub struct Fallback;

impl Desktop for Fallback {
    fn list(&self) -> Vec<Win> {
        Vec::new()
    }
    fn activate(&self, _: isize) {}
    fn minimize(&self, _: isize) {}
    fn close(&self, _: isize) {}
    fn watch(&self, _: Post<Change>) {}
}
