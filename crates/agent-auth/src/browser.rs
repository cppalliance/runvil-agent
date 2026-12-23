//! System browser launcher and masked TTY secret reader.

use std::io::{self, BufRead as _, Write as _};
use std::process::{Command, Stdio};

use url::Url;

use crate::error::AuthError;

/// Opens a validated `http` or `https` URL in the user's default system browser.
///
/// # Errors
/// Returns [`AuthError::InvalidUrl`] if `raw_url` is not a clean `http(s)` URL,
/// or [`AuthError::Io`] if no platform launcher could be spawned.
pub(crate) fn open_browser(raw_url: &str) -> Result<(), AuthError> {
    let parsed = Url::parse(raw_url).map_err(|err| AuthError::InvalidUrl(err.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AuthError::InvalidUrl(format!(
            "refusing to open non-http(s) URL scheme `{}`",
            parsed.scheme()
        )));
    }
    let clean = parsed.as_str();
    if clean.chars().any(char::is_control) {
        return Err(AuthError::InvalidUrl(String::from(
            "URL contains control characters",
        )));
    }
    launch_platform_browser(clean)
}

#[cfg(target_os = "windows")]
fn launch_platform_browser(url: &str) -> Result<(), AuthError> {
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
fn launch_platform_browser(url: &str) -> Result<(), AuthError> {
    Command::new("open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_platform_browser(url: &str) -> Result<(), AuthError> {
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
fn launch_platform_browser(_url: &str) -> Result<(), AuthError> {
    Err(AuthError::Io(io::Error::new(
        io::ErrorKind::Unsupported,
        "opening a browser is unsupported on this platform",
    )))
}

/// Reads a single secret line either from piped `stdin` (`from_stdin == true`)
/// or via masked TTY input (`rpassword::prompt_password`).
///
/// # Errors
/// Returns [`AuthError::Io`] on terminal or `stdin` read errors.
pub fn read_secret_line(prompt: &str, from_stdin: bool) -> Result<String, AuthError> {
    if from_stdin {
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        return Ok(line);
    }
    eprint!("{prompt}");
    io::stderr().flush()?;
    let secret = rpassword::read_password()?;
    Ok(secret)
}
