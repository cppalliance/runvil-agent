//! Cross-platform OS user-service registration, status reporting, manifest
//! rendering, and Cursor MCP configuration snippets.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::discovery::{DaemonInfo, RUN_DIR_ENV, ServiceConfig, build_serve_args};
use crate::error::ServiceError;
use crate::lifecycle::read_live_daemon;
use crate::probe::HealthSnapshot;

const WINDOWS_TASK_NAME: &str = "RunvilAgentServe";
#[cfg(target_os = "windows")]
const WINDOWS_TASK_FILE: &str = "RunvilAgentServe.xml";
const MACOS_SERVICE_LABEL: &str = "org.cppalliance.runvil.agent";
const LINUX_UNIT_NAME: &str = "runvil-agent.service";

/// Combined OS service registration and live daemon status snapshot.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ServiceStatus {
    /// Whether the user-level OS service definition is currently installed.
    pub installed: bool,
    /// Platform identifier (`"windows"`, `"macos"`, `"linux"`, or target OS).
    pub platform: String,
    /// OS service or scheduled-task name.
    pub service_name: String,
    /// Path to the service definition file when present on disk.
    pub definition_path: Option<String>,
    /// Live daemon connection metadata from `daemon.json`, when reachable.
    pub daemon: Option<DaemonInfo>,
    /// Live `/health` payload from the running daemon, when reachable.
    pub health: Option<HealthSnapshot>,
    /// Loopback MCP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    pub mcp_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServicePlatform {
    Windows,
    MacOs,
    Linux,
}

impl ServicePlatform {
    fn from_os(os: &str) -> Option<Self> {
        match os {
            "windows" => Some(Self::Windows),
            "macos" => Some(Self::MacOs),
            "linux" => Some(Self::Linux),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
        }
    }

    const fn service_name(self) -> &'static str {
        match self {
            Self::Windows => WINDOWS_TASK_NAME,
            Self::MacOs => MACOS_SERVICE_LABEL,
            Self::Linux => LINUX_UNIT_NAME,
        }
    }
}

/// Installs and starts the user-level Runvil daemon service for the current OS.
///
/// - **Windows**: writes Task Scheduler XML (`RunvilAgentServe.xml`) under the
///   runtime directory, registers `RunvilAgentServe` via `schtasks /Create`,
///   and starts the daemon via [`crate::ensure_running`] with
///   `idle_timeout_secs: None`.
/// - **macOS**: writes `~/Library/LaunchAgents/org.cppalliance.runvil.agent.plist`
///   and loads it via `launchctl bootout` + `launchctl bootstrap`.
/// - **Linux**: writes `~/.config/systemd/user/runvil-agent.service` and runs
///   `systemctl --user daemon-reload` + `systemctl --user enable --now`.
///
/// # Errors
///
/// Returns [`ServiceError::UnsupportedPlatform`] on unsupported operating
/// systems, [`ServiceError::ServiceCommandFailed`] if the OS service tool exits
/// non-zero, or [`ServiceError::Io`] / [`ServiceError::LaunchFailed`] on
/// filesystem or startup failures.
pub async fn install_service(config: &ServiceConfig) -> Result<ServiceStatus, ServiceError> {
    let platform = ServicePlatform::from_os(std::env::consts::OS)
        .ok_or_else(|| ServiceError::UnsupportedPlatform(std::env::consts::OS.to_owned()))?;

    let mut service_cfg = config.clone();
    service_cfg.idle_timeout_secs = None;

    let exe = service_cfg.resolve_exe_path()?;
    let args = build_serve_args(&service_cfg);
    let manifest = render_manifest(platform, &exe, &args, service_cfg.run_dir.as_deref());

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    install_platform_service(&service_cfg, &manifest).await?;
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = manifest;
        return Err(ServiceError::UnsupportedPlatform(
            std::env::consts::OS.to_owned(),
        ));
    }

    service_status(&service_cfg).await
}

/// Stops the running daemon and removes the user-level OS service registration.
///
/// Returns `Ok(true)` if either a running daemon was stopped or an installed OS
/// service definition was removed, or `Ok(false)` if nothing was installed or
/// running.
///
/// # Errors
///
/// Returns [`ServiceError::UnsupportedPlatform`] on unsupported operating
/// systems, [`ServiceError::ServiceCommandFailed`] if the OS service removal
/// command fails unexpectedly, or [`ServiceError::Io`] /
/// [`ServiceError::Timeout`] if stopping or cleanup fails.
pub async fn uninstall_service(dir: &Path) -> Result<bool, ServiceError> {
    if ServicePlatform::from_os(std::env::consts::OS).is_none() {
        return Err(ServiceError::UnsupportedPlatform(
            std::env::consts::OS.to_owned(),
        ));
    }
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    {
        uninstall_platform_service(dir).await
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = dir;
        Err(ServiceError::UnsupportedPlatform(
            std::env::consts::OS.to_owned(),
        ))
    }
}

/// Inspects OS service registration and probes any live daemon in `config`'s
/// runtime directory.
///
/// # Errors
///
/// Returns [`ServiceError::Io`] if querying `daemon.json` or inspecting the OS
/// service registration fails with an I/O error.
pub async fn service_status(config: &ServiceConfig) -> Result<ServiceStatus, ServiceError> {
    let dir = config.effective_run_dir();
    let live = read_live_daemon(&dir).await?;
    let (daemon, health) = match live {
        Some((info, snap)) => (Some(info), Some(snap)),
        None => (None, None),
    };

    let mcp_url = daemon.as_ref().map_or_else(
        || format!("http://127.0.0.1:{}/mcp", config.effective_port()),
        DaemonInfo::mcp_url,
    );

    let Some(platform) = ServicePlatform::from_os(std::env::consts::OS) else {
        return Ok(ServiceStatus {
            installed: false,
            platform: std::env::consts::OS.to_owned(),
            service_name: String::from("runvil-agent"),
            definition_path: None,
            daemon,
            health,
            mcp_url,
        });
    };

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let (installed, definition_path) = query_platform_installation(&dir).await;
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let (installed, definition_path) = (false, None);

    Ok(ServiceStatus {
        installed,
        platform: platform.name().to_owned(),
        service_name: platform.service_name().to_owned(),
        definition_path,
        daemon,
        health,
        mcp_url,
    })
}

/// Returns a compact JSON snippet for Cursor's `.cursor/mcp.json` configuring
/// both the loopback HTTP MCP URL (`http://127.0.0.1:<port>/mcp`) and the
/// `stdio` fallback (`runvil mcp`).
#[must_use]
pub fn cursor_mcp_snippet(port: u16) -> String {
    format!(
        "{{\n  \"mcpServers\": {{\n    \"runvil\": {{\n      \"url\": \"http://127.0.0.1:{port}/mcp\"\n    }},\n    \"runvil-stdio\": {{\n      \"command\": \"runvil\",\n      \"args\": [\"mcp\"]\n    }}\n  }}\n}}"
    )
}

fn render_manifest(
    platform: ServicePlatform,
    exe: &Path,
    args: &[String],
    run_dir: Option<&Path>,
) -> String {
    match platform {
        ServicePlatform::Windows => render_windows_task_xml(exe, args),
        ServicePlatform::MacOs => render_macos_plist(exe, args, run_dir),
        ServicePlatform::Linux => render_linux_systemd_unit(exe, args, run_dir),
    }
}

/// Renders the Windows Task Scheduler XML manifest launching `conhost.exe` with
/// `--headless "<exe>" <args...>`.
pub(crate) fn render_windows_task_xml(exe: &Path, args: &[String]) -> String {
    let mut cmd_args = String::from("--headless ");
    cmd_args.push_str(&quote_windows_arg(&exe.to_string_lossy(), true));
    for arg in args {
        cmd_args.push(' ');
        cmd_args.push_str(&quote_windows_arg(arg, false));
    }
    let escaped_args = xml_escape(&cmd_args);

    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
            "  <RegistrationInfo>\n",
            "    <Description>Runvil local agent daemon</Description>\n",
            "  </RegistrationInfo>\n",
            "  <Triggers>\n",
            "    <LogonTrigger>\n",
            "      <Enabled>true</Enabled>\n",
            "    </LogonTrigger>\n",
            "  </Triggers>\n",
            "  <Principals>\n",
            "    <Principal id=\"Author\">\n",
            "      <LogonType>InteractiveToken</LogonType>\n",
            "      <RunLevel>LeastPrivilege</RunLevel>\n",
            "    </Principal>\n",
            "  </Principals>\n",
            "  <Settings>\n",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n",
            "    <StartWhenAvailable>true</StartWhenAvailable>\n",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n",
            "    <RestartOnFailure>\n",
            "      <Interval>PT1M</Interval>\n",
            "      <Count>3</Count>\n",
            "    </RestartOnFailure>\n",
            "    <Enabled>true</Enabled>\n",
            "    <Hidden>true</Hidden>\n",
            "  </Settings>\n",
            "  <Actions Context=\"Author\">\n",
            "    <Exec>\n",
            "      <Command>conhost.exe</Command>\n",
            "      <Arguments>{escaped_args}</Arguments>\n",
            "    </Exec>\n",
            "  </Actions>\n",
            "</Task>\n",
        ),
        escaped_args = escaped_args
    )
}

/// Renders the macOS `launchd` user LaunchAgent property list.
pub(crate) fn render_macos_plist(exe: &Path, args: &[String], run_dir: Option<&Path>) -> String {
    let mut program_args = String::new();
    let _ = writeln!(
        program_args,
        "    <string>{}</string>",
        xml_escape(&exe.to_string_lossy())
    );
    for arg in args {
        let _ = writeln!(program_args, "    <string>{}</string>", xml_escape(arg));
    }

    let env_section = run_dir.map_or_else(String::new, |dir| {
        format!(
            "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>{RUN_DIR_ENV}</key>\n    <string>{}</string>\n  </dict>\n",
            xml_escape(&dir.to_string_lossy())
        )
    });

    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "  <key>Label</key>\n",
            "  <string>{label}</string>\n",
            "  <key>ProgramArguments</key>\n",
            "  <array>\n",
            "{program_args}",
            "  </array>\n",
            "{env_section}",
            "  <key>RunAtLoad</key>\n",
            "  <true/>\n",
            "  <key>KeepAlive</key>\n",
            "  <dict>\n",
            "    <key>SuccessfulExit</key>\n",
            "    <false/>\n",
            "  </dict>\n",
            "  <key>ProcessType</key>\n",
            "  <string>Interactive</string>\n",
            "</dict>\n",
            "</plist>\n",
        ),
        label = MACOS_SERVICE_LABEL,
        program_args = program_args,
        env_section = env_section,
    )
}

/// Renders the Linux `systemd --user` service unit file.
pub(crate) fn render_linux_systemd_unit(
    exe: &Path,
    args: &[String],
    run_dir: Option<&Path>,
) -> String {
    let mut exec_parts = Vec::with_capacity(args.len() + 1);
    exec_parts.push(quote_systemd_arg(&exe.to_string_lossy()));
    for arg in args {
        exec_parts.push(quote_systemd_arg(arg));
    }
    let exec_start = exec_parts.join(" ");

    let env_line = run_dir.map_or_else(String::new, |dir| {
        let escaped = escape_systemd_quoted(&format!("{RUN_DIR_ENV}={}", dir.to_string_lossy()));
        format!("Environment=\"{escaped}\"\n")
    });

    format!(
        "[Unit]\n\
         Description=Runvil local agent daemon\n\
         After=network.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec_start}\n\
         {env_line}\
         Restart=on-failure\n\
         RestartSec=1\n\
         TimeoutStopSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn quote_windows_arg(arg: &str, force_quote: bool) -> String {
    let needs_quote =
        force_quote || arg.is_empty() || arg.bytes().any(|b| b == b' ' || b == b'\t' || b == b'"');
    if !needs_quote {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0_usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..=backslashes * 2 {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

fn quote_systemd_arg(arg: &str) -> String {
    let escaped_specifiers = arg.replace('%', "%%");
    let needs_quote = escaped_specifiers.is_empty()
        || escaped_specifiers
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b == b'"' || b == b'\'' || b == b'\\');
    if !needs_quote {
        return escaped_specifiers;
    }
    format!("\"{}\"", escape_systemd_quoted(arg))
}

fn escape_systemd_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(target_os = "windows")]
async fn install_platform_service(
    config: &ServiceConfig,
    manifest: &str,
) -> Result<(), ServiceError> {
    let dir = config.effective_run_dir();
    crate::discovery::ensure_private_dir(&dir)?;
    let xml_path = dir.join(WINDOWS_TASK_FILE);
    std::fs::write(&xml_path, manifest)?;

    let xml_str = xml_path.to_string_lossy().into_owned();
    run_checked_command(
        "schtasks",
        &["/Create", "/TN", WINDOWS_TASK_NAME, "/XML", &xml_str, "/F"],
    )
    .await?;

    let _ = crate::lifecycle::ensure_running(config).await?;
    Ok(())
}

#[cfg(target_os = "windows")]
async fn uninstall_platform_service(dir: &Path) -> Result<bool, ServiceError> {
    let stopped = crate::lifecycle::stop_daemon(dir).await?;
    let mut removed = false;

    let query = run_raw_command("schtasks", &["/Query", "/TN", WINDOWS_TASK_NAME]).await;
    if query.is_ok_and(|out| out.status.success()) {
        run_checked_command("schtasks", &["/Delete", "/TN", WINDOWS_TASK_NAME, "/F"]).await?;
        removed = true;
    }

    let xml_path = dir.join(WINDOWS_TASK_FILE);
    match std::fs::remove_file(&xml_path) {
        Ok(()) => removed = true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(ServiceError::Io(err)),
    }

    Ok(stopped || removed)
}

#[cfg(target_os = "windows")]
async fn query_platform_installation(dir: &Path) -> (bool, Option<String>) {
    let xml_path = dir.join(WINDOWS_TASK_FILE);
    let installed = run_raw_command("schtasks", &["/Query", "/TN", WINDOWS_TASK_NAME])
        .await
        .is_ok_and(|out| out.status.success());
    let def_path = xml_path.exists().then(|| xml_path.display().to_string());
    (installed, def_path)
}

#[cfg(target_os = "macos")]
async fn install_platform_service(
    _config: &ServiceConfig,
    manifest: &str,
) -> Result<(), ServiceError> {
    let plist_path = macos_plist_path()?;
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&plist_path, manifest)?;

    let uid = current_unix_uid().await?;
    let domain = format!("gui/{uid}");
    let target = format!("{domain}/{MACOS_SERVICE_LABEL}");
    let plist_str = plist_path.to_string_lossy().into_owned();

    let _ = run_raw_command("launchctl", &["bootout", &target]).await;
    run_checked_command("launchctl", &["bootstrap", &domain, &plist_str]).await?;
    Ok(())
}

#[cfg(target_os = "macos")]
async fn uninstall_platform_service(dir: &Path) -> Result<bool, ServiceError> {
    let stopped = crate::lifecycle::stop_daemon(dir).await?;
    let mut removed = false;

    if let Ok(uid) = current_unix_uid().await {
        let target = format!("gui/{uid}/{MACOS_SERVICE_LABEL}");
        if run_raw_command("launchctl", &["bootout", &target])
            .await
            .is_ok_and(|out| out.status.success())
        {
            removed = true;
        }
    }

    if let Ok(plist_path) = macos_plist_path() {
        match std::fs::remove_file(&plist_path) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ServiceError::Io(err)),
        }
    }

    Ok(stopped || removed)
}

#[cfg(target_os = "macos")]
async fn query_platform_installation(_dir: &Path) -> (bool, Option<String>) {
    let Ok(plist_path) = macos_plist_path() else {
        return (false, None);
    };
    let exists = tokio::fs::try_exists(&plist_path).await.unwrap_or(false);
    let def_path = exists.then(|| plist_path.display().to_string());
    (exists, def_path)
}

#[cfg(target_os = "macos")]
fn macos_plist_path() -> Result<std::path::PathBuf, ServiceError> {
    let home = crate::discovery::home_dir().ok_or_else(|| {
        ServiceError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "HOME environment variable is not set",
        ))
    })?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{MACOS_SERVICE_LABEL}.plist")))
}

#[cfg(target_os = "macos")]
async fn current_unix_uid() -> Result<String, ServiceError> {
    let output = run_checked_command("id", &["-u"]).await?;
    let uid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if uid.is_empty() {
        return Err(ServiceError::ServiceCommandFailed(String::from(
            "`id -u` returned empty output",
        )));
    }
    Ok(uid)
}

#[cfg(target_os = "linux")]
async fn install_platform_service(
    _config: &ServiceConfig,
    manifest: &str,
) -> Result<(), ServiceError> {
    let unit_path = linux_unit_path()?;
    if let Some(parent) = unit_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&unit_path, manifest)?;

    run_checked_command("systemctl", &["--user", "daemon-reload"]).await?;
    run_checked_command("systemctl", &["--user", "enable", "--now", LINUX_UNIT_NAME]).await?;
    Ok(())
}

#[cfg(target_os = "linux")]
async fn uninstall_platform_service(dir: &Path) -> Result<bool, ServiceError> {
    let stopped = crate::lifecycle::stop_daemon(dir).await?;
    let mut removed = false;

    if run_raw_command(
        "systemctl",
        &["--user", "disable", "--now", LINUX_UNIT_NAME],
    )
    .await
    .is_ok_and(|out| out.status.success())
    {
        removed = true;
    }

    if let Ok(unit_path) = linux_unit_path() {
        match std::fs::remove_file(&unit_path) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(ServiceError::Io(err)),
        }
    }

    let _ = run_raw_command("systemctl", &["--user", "daemon-reload"]).await;
    Ok(stopped || removed)
}

#[cfg(target_os = "linux")]
async fn query_platform_installation(_dir: &Path) -> (bool, Option<String>) {
    let Ok(unit_path) = linux_unit_path() else {
        return (false, None);
    };
    if !unit_path.exists() {
        return (false, None);
    }
    let def_path = Some(unit_path.display().to_string());
    let installed =
        match run_raw_command("systemctl", &["--user", "is-enabled", LINUX_UNIT_NAME]).await {
            Ok(out) if !out.status.success() => {
                let state = String::from_utf8_lossy(&out.stdout);
                !matches!(state.trim(), "disabled" | "masked")
            }
            Ok(_) | Err(_) => true,
        };
    (installed, def_path)
}

#[cfg(target_os = "linux")]
fn linux_unit_path() -> Result<std::path::PathBuf, ServiceError> {
    let home = crate::discovery::home_dir().ok_or_else(|| {
        ServiceError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "HOME environment variable is not set",
        ))
    })?;
    Ok(home
        .join(".config")
        .join("systemd")
        .join("user")
        .join(LINUX_UNIT_NAME))
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
async fn run_raw_command(
    program: &str,
    args: &[&str],
) -> Result<std::process::Output, std::io::Error> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().await
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
async fn run_checked_command(
    program: &str,
    args: &[&str],
) -> Result<std::process::Output, ServiceError> {
    let output = run_raw_command(program, args).await.map_err(|err| {
        ServiceError::ServiceCommandFailed(format!("failed to invoke `{program}`: {err}"))
    })?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(ServiceError::ServiceCommandFailed(format!(
        "`{program} {}` exited with {}: {detail}",
        args.join(" "),
        output.status
    )))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn renders_windows_task_scheduler_xml() {
        let exe = Path::new(r"C:\Program Files\Runvil & Co\runvil.exe");
        let args = vec![
            String::from("serve"),
            String::from("--port"),
            String::from("8190"),
            String::from("--no-keyring"),
        ];
        let xml = render_windows_task_xml(exe, &args);

        assert!(xml.contains("<LogonTrigger>"), "{xml}");
        assert!(
            xml.contains("<LogonType>InteractiveToken</LogonType>"),
            "{xml}"
        );
        assert!(
            xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"),
            "{xml}"
        );
        assert!(xml.contains("<RestartOnFailure>"), "{xml}");
        assert!(xml.contains("<Interval>PT1M</Interval>"), "{xml}");
        assert!(xml.contains("<Count>3</Count>"), "{xml}");
        assert!(
            xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"),
            "{xml}"
        );
        assert!(
            xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"),
            "{xml}"
        );
        assert!(xml.contains("<Command>conhost.exe</Command>"), "{xml}");
        assert!(
            xml.contains(
                "<Arguments>--headless &quot;C:\\Program Files\\Runvil &amp; Co\\runvil.exe&quot; serve --port 8190 --no-keyring</Arguments>"
            ),
            "{xml}"
        );
    }

    #[test]
    fn renders_macos_launch_agent_plist() {
        let exe = Path::new("/usr/local/bin/runvil");
        let args = vec![
            String::from("serve"),
            String::from("--port"),
            String::from("8200"),
            String::from("--search-rps"),
            String::from("2"),
        ];
        let plist = render_macos_plist(exe, &args, Some(Path::new("/tmp/run&dir")));

        assert!(
            plist.contains("<string>org.cppalliance.runvil.agent</string>"),
            "{plist}"
        );
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"), "{plist}");
        assert!(
            plist.contains("<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>"),
            "{plist}"
        );
        assert!(
            plist.contains("<key>ProcessType</key>\n  <string>Interactive</string>"),
            "{plist}"
        );
        assert!(
            plist.contains("<string>/usr/local/bin/runvil</string>"),
            "{plist}"
        );
        assert!(plist.contains("<string>--port</string>"), "{plist}");
        assert!(plist.contains("<string>8200</string>"), "{plist}");
        assert!(plist.contains("<key>RUNVIL_RUN_DIR</key>"), "{plist}");
        assert!(
            plist.contains("<string>/tmp/run&amp;dir</string>"),
            "{plist}"
        );
    }

    #[test]
    fn renders_linux_systemd_user_unit() {
        let exe = Path::new("/opt/runvil bin/runvil");
        let args = vec![
            String::from("serve"),
            String::from("--port"),
            String::from("8190"),
        ];
        let unit = render_linux_systemd_unit(exe, &args, Some(Path::new("/var/tmp/100%/run")));

        assert!(
            unit.contains("ExecStart=\"/opt/runvil bin/runvil\" serve --port 8190"),
            "{unit}"
        );
        assert!(unit.contains("Restart=on-failure"), "{unit}");
        assert!(unit.contains("RestartSec=1"), "{unit}");
        assert!(unit.contains("TimeoutStopSec=10"), "{unit}");
        assert!(
            unit.contains("Environment=\"RUNVIL_RUN_DIR=/var/tmp/100%%/run\""),
            "{unit}"
        );
        assert!(unit.contains("WantedBy=default.target"), "{unit}");
    }

    #[test]
    fn cursor_mcp_snippet_is_valid_json_with_http_and_stdio_entries() {
        let snippet = cursor_mcp_snippet(8190);
        let parsed: serde_json::Value =
            serde_json::from_str(&snippet).expect("snippet must be valid JSON");
        assert_eq!(
            parsed["mcpServers"]["runvil"]["url"],
            "http://127.0.0.1:8190/mcp"
        );
        assert_eq!(parsed["mcpServers"]["runvil-stdio"]["command"], "runvil");
        assert_eq!(parsed["mcpServers"]["runvil-stdio"]["args"][0], "mcp");
    }
}
