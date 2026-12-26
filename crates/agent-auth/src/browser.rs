//! System browser launcher and masked TTY secret reader.

use std::io::{self, BufRead as _, Write as _};
use std::process::{Command, Stdio};

use runvil_types::Error;
use url::Url;

use crate::error::io_error;

/// Opens a validated `http` or `https` URL in the user's default system browser.
///
/// # Errors
/// Returns an error for invalid URLs or unavailable platform launchers.
pub(crate) fn open_browser(raw_url: &str) -> Result<(), Error> {
    let parsed =
        Url::parse(raw_url).map_err(|_| Error::setup("invalid_url", "invalid browser URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::setup(
            "invalid_url",
            "browser URL must use HTTP or HTTPS",
        ));
    }
    let clean = parsed.as_str();
    if clean.chars().any(char::is_control) {
        return Err(Error::setup(
            "invalid_url",
            "URL contains control characters",
        ));
    }
    launch_platform_browser(clean).map_err(io_error("could not launch the browser"))
}

#[cfg(target_os = "windows")]
fn launch_platform_browser(url: &str) -> io::Result<()> {
    Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn launch_platform_browser(url: &str) -> io::Result<()> {
    Command::new("open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_platform_browser(url: &str) -> io::Result<()> {
    if std::env::var_os("WSL_DISTRO_NAME").is_some()
        && Command::new("wslview")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    {
        return Ok(());
    }
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(not(any(target_os = "windows", unix)))]
fn launch_platform_browser(_url: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "opening a browser is unsupported on this platform",
    ))
}

/// Reads a single secret line either from piped `stdin` (`from_stdin == true`)
/// or via masked TTY input (`rpassword::prompt_password`).
///
/// # Errors
/// Returns an I/O error if the prompt or credential cannot be read or written.
pub fn read_secret_line(prompt: &str, from_stdin: bool) -> Result<String, Error> {
    if from_stdin {
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(io_error("could not read the key from stdin"))?;
        return Ok(line);
    }
    let mut stderr = io::stderr().lock();
    write!(stderr, "{prompt}")
        .and_then(|()| stderr.flush())
        .map_err(io_error("could not display the key prompt"))?;
    drop(stderr);
    rpassword::read_password().map_err(io_error("could not read the key from the terminal"))
}
