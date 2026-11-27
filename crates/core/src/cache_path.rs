//! Location of the optional, disposable Insights cache.
use std::path::{Path, PathBuf};

/// Return the cache database path, or `None` when caching is disabled or no home is known.
#[cfg(not(windows))]
pub fn insights_file() -> Option<PathBuf> {
    resolve(
        std::env::var_os("LOUPE_NO_CACHE").as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("LOUPE_INSTALL_NAME").as_deref(),
    )
}

/// Windows: `%LOCALAPPDATA%\<name>\cache\insights.sqlite3`. LocalAppData is the per-user,
/// non-roaming folder Windows names for caches (FOLDERID_LocalAppData); the `cache`
/// folder keeps the store apart from anything else installed under the same name.
#[cfg(windows)]
pub fn insights_file() -> Option<PathBuf> {
    resolve_local(
        std::env::var_os("LOUPE_NO_CACHE").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("LOUPE_INSTALL_NAME").as_deref(),
    )
}

#[cfg(windows)]
fn resolve_local(
    disabled: Option<&std::ffi::OsStr>,
    local: Option<&std::ffi::OsStr>,
    name: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if disabled == Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let base = local.map(Path::new).filter(|path| path.is_absolute())?;
    let name = name.and_then(|s| s.to_str()).filter(|s| valid_name(s)).unwrap_or("loupe");
    Some(base.join(name).join("cache").join("insights.sqlite3"))
}

#[cfg_attr(windows, allow(dead_code))]
fn resolve(
    disabled: Option<&std::ffi::OsStr>,
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    name: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if disabled == Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let base = xdg
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
        .or_else(|| {
            home.map(Path::new)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".cache"))
        })?;
    let mut dir = base.join("loupe");
    if let Some(name) = name.and_then(|s| s.to_str()).filter(|s| valid_name(s)) {
        if name != "loupe" {
            dir = base.join(name);
        }
    }
    Some(dir.join("insights.sqlite3"))
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.bytes();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    #[cfg(not(windows))]
    fn path(disabled: &str, xdg: &str, home: &str, name: &str) -> Option<PathBuf> {
        resolve(
            Some(OsStr::new(disabled)),
            Some(OsStr::new(xdg)),
            Some(OsStr::new(home)),
            Some(OsStr::new(name)),
        )
    }
    #[cfg(not(windows))]
    #[test]
    fn cache_paths_follow_xdg_and_install_name() {
        assert_eq!(
            path("", "/cache", "/home/u", "loupe"),
            Some("/cache/loupe/insights.sqlite3".into())
        );
        assert_eq!(
            path("", "/cache", "/home/u", "other"),
            Some("/cache/other/insights.sqlite3".into())
        );
        assert_eq!(
            path("", "relative", "/home/u", "../bad"),
            Some("/home/u/.cache/loupe/insights.sqlite3".into())
        );
        assert_eq!(path("1", "/cache", "/home/u", ""), None);
        assert_eq!(path("", "relative", "relative", ""), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_cache_paths_follow_local_app_data_and_install_name() {
        let path = |disabled: &str, local: &str, name: &str| {
            resolve_local(Some(OsStr::new(disabled)), Some(OsStr::new(local)), Some(OsStr::new(name)))
        };
        let local = r"C:\Users\u\AppData\Local";
        assert_eq!(path("", local, "loupe"), Some(r"C:\Users\u\AppData\Local\loupe\cache\insights.sqlite3".into()));
        assert_eq!(path("", local, "other"), Some(r"C:\Users\u\AppData\Local\other\cache\insights.sqlite3".into()));
        assert_eq!(path("", local, "..\\bad"), Some(r"C:\Users\u\AppData\Local\loupe\cache\insights.sqlite3".into()));
        assert_eq!(path("1", local, ""), None);
        assert_eq!(path("", "relative", ""), None);
        assert_eq!(path("", r"\no-drive", ""), None);
    }
}
