//! Launch external HTTP(S) URLs outside the Teams Linux systemd scope.
//!
//! Spawning `xdg-open` directly as a child process inherits the parent cgroup
//! (`app-gnome-io.github.gutopardini.TeamsLinux-*.scope`), which can trap
//! browser subprocesses inside the Teams scope so system monitors attribute
//! browser RAM to Teams and terminate the browser when Teams is ended.
//!
//! On Linux we prefer the desktop `org.freedesktop.portal.OpenURI` D-Bus portal
//! (launched by the desktop session outside our cgroup) and fall back to a
//! transient `systemd-run --user` unit before falling back to `webbrowser`.

use crate::i18n::tr;
use std::time::Duration;

const MAX_URL_BYTES: usize = 8 * 1024;
const PORTAL_TIMEOUT: Duration = Duration::from_secs(5);

pub fn validate_url(raw: &str) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(tr("Could not open the link in your browser.").to_owned());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| tr("Could not open the link in your browser.").to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(tr("Could not open the link in your browser.").to_owned());
    }
    Ok(parsed)
}

pub fn open(raw: &str) -> Result<(), String> {
    let parsed = validate_url(raw)?;
    let url_str = parsed.as_str();

    #[cfg(target_os = "linux")]
    {
        if open_via_portal(url_str).is_ok() {
            return Ok(());
        }
        if open_via_systemd_run(url_str).is_ok() {
            return Ok(());
        }
    }

    webbrowser::open(url_str)
        .map_err(|_| tr("Could not open the link in your browser.").to_owned())
}

#[cfg(target_os = "linux")]
/// Process-long Tokio runtime shared by every `ashpd` portal call.
///
/// `ashpd` caches a single process-global `zbus::Connection` in a `OnceLock`,
/// and `zbus` (with the `tokio` feature) spawns its D-Bus socket reader onto
/// whichever Tokio runtime runs the first portal request. Using disposable
/// `new_current_thread()` runtimes drops that reader task after the first call,
/// wedging every subsequent portal call (ScreenCast, OpenURI, FileChooser).
pub(crate) fn portal_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RUNTIME: std::sync::OnceLock<Option<tokio::runtime::Runtime>> =
        std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("teams-portal")
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}

#[cfg(target_os = "linux")]
fn open_via_portal(url_str: &str) -> Result<(), ()> {
    let uri = ashpd::url::Url::parse(url_str).map_err(|_| ())?;
    let runtime = portal_runtime().ok_or(())?;
    runtime.block_on(async move {
        let request = tokio::time::timeout(
            PORTAL_TIMEOUT,
            ashpd::desktop::open_uri::OpenFileRequest::default().send_uri(&uri),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        request.response().map_err(|_| ())
    })
}

#[cfg(target_os = "linux")]
fn open_via_systemd_run(url_str: &str) -> Result<(), ()> {
    use std::process::{Command, Stdio};
    let status = Command::new("systemd-run")
        .args([
            "--user",
            "--collect",
            "--no-block",
            "--quiet",
            "--",
            "xdg-open",
            url_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| ())?;
    if status.success() {
        Ok(())
    } else {
        Err(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_url_allows_only_http_and_https_with_host() {
        assert!(validate_url("https://teams.microsoft.com/meet/123").is_ok());
        assert!(validate_url("http://example.com/path?a=1").is_ok());
        for rejected in [
            "",
            "   ",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "mailto:user@example.com",
            "https://example.com/\nline",
            "https://",
        ] {
            assert!(
                validate_url(rejected).is_err(),
                "expected rejection for {rejected:?}"
            );
        }
        let oversized = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES + 1));
        assert!(validate_url(&oversized).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_runtime_keeps_background_tasks_alive_across_calls() {
        let rt = portal_runtime().expect("portal runtime");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<u32>(2);
        rt.block_on(async move {
            tokio::spawn(async move {
                let _ = tx.send(42).await;
            });
        });
        let received = rt.block_on(async move {
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .ok()
                .flatten()
        });
        assert_eq!(received, Some(42));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_run_launches_command_outside_current_cgroup_scope() {
        use std::process::Command;

        let Ok(own_cgroup) = std::fs::read_to_string("/proc/self/cgroup") else {
            return;
        };
        let own_cgroup = own_cgroup.trim().to_owned();
        if own_cgroup.is_empty() {
            return;
        }
        let probe = Command::new("systemd-run")
            .args([
                "--user",
                "--collect",
                "--wait",
                "--pipe",
                "--quiet",
                "--",
                "/bin/cat",
                "/proc/self/cgroup",
            ])
            .output();
        let Ok(output) = probe else {
            return;
        };
        if !output.status.success() {
            // Headless CI containers may not have a systemd user bus.
            return;
        }
        let child_cgroup = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            !child_cgroup.is_empty() && child_cgroup != own_cgroup,
            "transient unit must not inherit caller cgroup (own={own_cgroup}, child={child_cgroup})"
        );
    }
}
