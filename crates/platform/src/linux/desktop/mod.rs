//! Which desktop is running, chosen once, and what it can do with windows.
mod wayland;

use super::wins::{Change, Win};
use crate::Post;
use std::sync::OnceLock;

/// What a compositor has to offer. An `id` is a `Win::hwnd`, and only its own backend knows what it stands for.
pub trait Desktop: Send + Sync {
    fn list(&self) -> Vec<Win>;
    fn activate(&self, id: isize);
    fn minimize(&self, id: isize);
    fn close(&self, id: isize);
    /// Returns at once; whatever has to wait for changes does so on a thread of its own.
    fn watch(&self, post: Post<Change>);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Hyprland,
    Gnome,
    Kde,
    Wayland,
}

/// `signature` is `HYPRLAND_INSTANCE_SIGNATURE`, `desktops` is `XDG_CURRENT_DESKTOP`.
fn detect(signature: Option<&str>, desktops: Option<&str>) -> Kind {
    if signature.is_some() {
        return Kind::Hyprland;
    }
    for name in desktops.unwrap_or_default().split(':') {
        match name.to_ascii_lowercase().as_str() {
            "hyprland" => return Kind::Hyprland,
            "gnome" => return Kind::Gnome,
            "kde" => return Kind::Kde,
            _ => {}
        }
    }
    Kind::Wayland
}

pub fn current() -> &'static dyn Desktop {
    static CURRENT: OnceLock<Box<dyn Desktop>> = OnceLock::new();
    CURRENT
        .get_or_init(|| {
            let var = |name| std::env::var(name).ok();
            match detect(var("HYPRLAND_INSTANCE_SIGNATURE").as_deref(), var("XDG_CURRENT_DESKTOP").as_deref()) {
                // None of them has a backend of its own yet.
                Kind::Hyprland | Kind::Gnome | Kind::Kde | Kind::Wayland => Box::new(wayland::Fallback),
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_is_told_from_the_environment() {
        for (signature, desktops, kind) in [
            (Some("abc"), Some("KDE"), Kind::Hyprland),
            (None, Some("Hyprland"), Kind::Hyprland),
            (None, Some("ubuntu:GNOME"), Kind::Gnome),
            (None, Some("kde"), Kind::Kde),
            (None, Some("sway:wlroots"), Kind::Wayland),
            (None, Some("GNOME-Flashback"), Kind::Wayland),
            (None, Some(""), Kind::Wayland),
            (None, None, Kind::Wayland),
        ] {
            assert_eq!(detect(signature, desktops), kind, "{signature:?} {desktops:?}");
        }
    }
}
