//! What differs by operating system: launching a browser and showing a path.

use std::path::Path;

// ========================================================================
// Constants
// ========================================================================

/// Where [`OPENERS`] puts the URL.
const URL_PLACEHOLDER: &str = "{url}";

/// The openers to try, in order, each a program and its arguments.
///
/// The empty `""` is the window title `start` expects as its first argument;
/// without it, a URL containing spaces is parsed as the title instead of opened.
#[cfg(windows)]
const OPENERS: &[(&str, &[&str])] = &[("cmd", &["/C", "start", "", URL_PLACEHOLDER])];

#[cfg(target_os = "macos")]
const OPENERS: &[(&str, &[&str])] = &[("open", &[URL_PLACEHOLDER])];

/// Linux and the BSDs have no single reliable opener. `xdg-open` is the
/// standard, but exits non-zero when no default browser is configured, so
/// `gio open` (often the very handler `xdg-open` would have reached) follows
/// it. Both launch the browser detached and return, so waiting on them never
/// blocks on the browser window. Direct-browser aliases like `x-www-browser`
/// are deliberately absent: they `exec` the browser itself, so waiting on one
/// would freeze the login flow until the browser closed.
#[cfg(all(unix, not(target_os = "macos")))]
const OPENERS: &[(&str, &[&str])] = &[
    ("xdg-open", &[URL_PLACEHOLDER]),
    ("gio", &["open", URL_PLACEHOLDER]),
];

// ========================================================================
// Functions
// ========================================================================

/// `path` formatted for a human to read: Windows's `\\?\` extended-length
/// prefix stripped wherever stripping it is safe, unchanged on every other OS.
///
/// The working directory is already normalized this way at the source (see
/// [`crate::bootstrap`]), so this is a second, defensive pass for anything
/// derived from a path this crate did not canonicalize itself; cheap, since
/// `dunce::simplified` borrows rather than re-resolving the filesystem.
pub(crate) fn display_path(path: &Path) -> String {
    dunce::simplified(path).display().to_string()
}

/// Whether `program` ran and exited successfully.
///
/// `false` covers every reason an opener is unusable here: the binary is
/// missing, the OS refused the spawn, or the process exited non-zero (e.g.
/// `xdg-open` printing "no default browser"), so a caller can simply try the
/// next candidate without distinguishing them.
///
/// The opener is detached from summer's terminal on every handle: `xdg-open`
/// can delegate to `exo-open` or `gio`, whose GLib warnings would splatter the
/// raw-mode TUI, and an opener that inherited stdin could swallow a keystroke
/// meant for a permission prompt. The browser itself is started by
/// the desktop session over DBus, outside summer's process tree.
fn opener_succeeded(program: &str, args: &[&str]) -> bool {
    let Ok(mut child) = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    child.wait().map(|status| status.success()).unwrap_or(false)
}

/// Open `url` with the OS's default browser, for `/login`'s device flow.
///
/// Shells out to the OS's own opener rather than pulling in a crate: this only
/// ever launches a browser and reads the opener's exit status to decide whether
/// to fall back to the next one.
///
/// Returns `Err` when no opener succeeded, so the device flow can print an
/// honest "open the URL yourself" instead of claiming a launch that never
/// happened.
pub(crate) fn open_url(url: &str) -> std::io::Result<()> {
    if OPENERS
        .iter()
        .any(|(program, args)| opener_succeeded(program, &with_url(args, url)))
    {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no browser opener succeeded (tried {})", tried()),
        ))
    }
}

/// `args` with the URL put where the `{url}` placeholder stands.
fn with_url<'a>(args: &[&'a str], url: &'a str) -> Vec<&'a str> {
    args.iter()
        .map(|arg| if *arg == URL_PLACEHOLDER { url } else { arg })
        .collect()
}

/// The openers [`open_url`] tried, for its error.
fn tried() -> String {
    OPENERS
        .iter()
        .map(|(program, _)| *program)
        .collect::<Vec<_>>()
        .join(", ")
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn display_path_strips_the_extended_length_prefix() {
        let path = Path::new(r"\\?\D:\Workspace\summer-code");
        assert_eq!(display_path(path), r"D:\Workspace\summer-code");
    }

    #[test]
    fn display_path_leaves_a_verbatim_unc_path_as_is() {
        // `dunce::simplified` only strips the prefix from a verbatim *disk*
        // path (`\\?\C:\...`); a verbatim UNC path keeps it, since collapsing
        // `\\?\UNC\server\share` to `\\server\share` can change which share
        // legacy path resolution reaches.
        let path = Path::new(r"\\?\UNC\server\share\dir");
        assert_eq!(display_path(path), r"\\?\UNC\server\share\dir");
    }

    #[test]
    fn display_path_leaves_an_unprefixed_path_alone() {
        let path = Path::new(r"D:\Workspace\summer-code");
        assert_eq!(display_path(path), r"D:\Workspace\summer-code");
    }
}
