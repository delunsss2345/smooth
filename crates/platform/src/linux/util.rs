//! Small helpers shared by the other modules.
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A file that another program keeps. Nobody promises how long it is, and one that is far too long is as good as none.
pub fn read(path: impl AsRef<Path>) -> Option<String> {
    const MOST: u64 = 8 << 20;
    let mut b = vec![];
    std::fs::File::open(path).ok()?.take(MOST + 1).read_to_end(&mut b).ok()?;
    (b.len() as u64 <= MOST).then(|| String::from_utf8_lossy(&b).into_owned())
}

/// A folder from the environment. An empty or relative one counts as not set, as the XDG rules say.
fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|p| p.is_absolute())
}

pub(crate) fn home() -> Option<PathBuf> {
    absolute(std::env::var_os("HOME"))
}

/// `SMOOTH_HOME` for tests and portable use, else `$XDG_DATA_HOME/Smooth`, else `~/.local/share/Smooth`.
pub fn data_dir() -> PathBuf {
    data_dir_from(std::env::var_os("SMOOTH_HOME"), std::env::var_os("XDG_DATA_HOME"), home())
}
fn data_dir_from(own: Option<OsString>, data: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    if let Some(p) = own.filter(|p| !p.is_empty()) {
        return p.into();
    }
    let base = absolute(data).or_else(|| home.map(|h| h.join(".local/share"))).unwrap_or_else(std::env::temp_dir);
    base.join(smooth_core::APP)
}

/// Where downloads go, as the user set it up in `user-dirs.dirs`.
pub(crate) fn download_dir() -> Option<PathBuf> {
    let home = home()?;
    let config = absolute(std::env::var_os("XDG_CONFIG_HOME")).unwrap_or_else(|| home.join(".config"));
    let set = read(config.join("user-dirs.dirs")).and_then(|text| user_dir(&text, "XDG_DOWNLOAD_DIR", &home));
    Some(set.unwrap_or_else(|| home.join("Downloads")))
}
/// One folder from `user-dirs.dirs`, which has lines like `XDG_DOWNLOAD_DIR="$HOME/Downloads"`.
fn user_dir(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    // The file is meant for a shell, so the last line wins.
    let value = text.lines().rev().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))?;
    let value = value.strip_prefix('"')?.strip_suffix('"')?;
    let (under_home, rest) = match value.strip_prefix("$HOME") {
        Some(rest) => (true, rest.trim_start_matches('/')),
        None => (false, value),
    };
    let (mut plain, mut chars) = (String::new(), rest.chars());
    while let Some(c) = chars.next() {
        plain.push(if c == '\\' { chars.next()? } else { c });
    }
    match under_home {
        true if plain.is_empty() => Some(home.into()),
        true => Some(home.join(plain)),
        false => Some(PathBuf::from(plain)).filter(|p| p.is_absolute()),
    }
}

pub fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).stack_size(512 * 1024).spawn(f) {
        eprintln!("cannot start a thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_kept_where_the_environment_says() {
        let at = |own: Option<&str>, data: Option<&str>| data_dir_from(own.map(Into::into), data.map(Into::into), Some("/home/me".into()));
        let usual = Path::new("/home/me/.local/share").join(smooth_core::APP);
        assert_eq!(at(Some("/tmp/s"), Some("/data")), Path::new("/tmp/s"));
        assert_eq!(at(None, Some("/data")), Path::new("/data").join(smooth_core::APP));
        assert_eq!(at(Some(""), Some("relative")), usual);
        assert_eq!(at(None, None), usual);
    }

    #[test]
    fn reads_user_dirs() {
        let get = |text| user_dir(text, "XDG_DOWNLOAD_DIR", Path::new("/home/me"));
        assert_eq!(get("# x\nXDG_MUSIC_DIR=\"$HOME/M\"\nXDG_DOWNLOAD_DIR=\"$HOME/Pobrane \\\"1\\\"\"\n"), Some("/home/me/Pobrane \"1\"".into()));
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"/mnt/d\""), Some("/mnt/d".into()));
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"$HOME/\""), Some("/home/me".into()));
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"relative\""), None);
        assert_eq!(get("#XDG_DOWNLOAD_DIR=\"/a\""), None);
    }

    #[test]
    fn a_file_that_is_not_there_is_not_read() {
        assert_eq!(read("/no/such/file"), None);
    }
}
