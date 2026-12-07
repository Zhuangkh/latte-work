//! Explicit, current-user Task Scheduler management. SSH may run an installed task.
use anyhow::{Context, Result, bail, ensure};
use latte_work_platform::{
    ipc::{self, Endpoint, Stream},
    process,
};
use latte_work_protocol::lifecycle::{Request, Response};
use std::{
    ffi::{OsStr, OsString},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

const HOST_NAME: &str = "continue-task-host.exe";
const HOST_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/continue-task-host.exe"));
const SETUP: &str = "Run latte-continue-server.exe daemon install and daemon start in the remote user's local session";
fn parse(args: &[OsString]) -> Result<(&str, PathBuf)> {
    let action = args
        .first()
        .and_then(|s| s.to_str())
        .context("Expected daemon install|uninstall|start|stop|status")?;
    ensure!(
        ["install", "uninstall", "start", "stop", "status"].contains(&action),
        "Unknown daemon operation"
    );
    let path = match &args[1..] {
        [] => super::host_paths::default_state_dir()?,
        [flag, path] if flag == "--state-dir" && !path.is_empty() => PathBuf::from(path),
        _ => bail!("Expected [--state-dir PATH]"),
    };
    Ok((action, path))
}
fn system_exe(name: &str) -> Result<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("SystemRoot unavailable")?;
    Ok(root.join("System32").join(name))
}
fn task_name(endpoint: &Endpoint) -> Result<String> {
    let address = endpoint.address();
    let suffix = address.rsplit('\\').next().context("Invalid endpoint")?;
    Ok(format!("Continue-{suffix}"))
}
// Windows paths cannot contain double quotes. Double trailing backslashes before
// closing the quoted argument, including when the argument is a drive root.
fn quoted(path: &Path) -> Result<String> {
    let s = path.to_str().context("Task path must be Unicode")?;
    ensure!(
        path.is_absolute() && !s.contains('"') && !s.chars().any(char::is_control),
        "Invalid task path"
    );
    Ok(format!(
        "\"{s}{}\"",
        "\\".repeat(s.chars().rev().take_while(|&c| c == '\\').count())
    ))
}
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn definition(exe: &Path, state: &Path, host: &Path, sid: &str) -> Result<String> {
    ensure!(
        exe.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("latte-continue-server.exe")),
        "Install the standalone binary under its distribution name latte-continue-server.exe"
    );
    let args = format!("{} {}", quoted(exe)?, quoted(state)?);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<RegistrationInfo><Description>Continue local host server</Description></RegistrationInfo>
<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="user"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings>
<Actions Context="user"><Exec><Command>{host}</Command><Arguments>{args}</Arguments></Exec></Actions></Task>"#,
        sid = xml(sid),
        host = xml(host.to_str().context("Invalid system directory")?),
        args = xml(&args)
    ))
}
async fn scheduler(args: &[&OsStr]) -> Result<bool> {
    let mut cmd = tokio::process::Command::new(system_exe("schtasks.exe")?);
    cmd.args(args).creation_flags(0x08000000);
    let (status, _) = process::output(&mut cmd, Duration::from_secs(5), 64 * 1024).await?;
    Ok(status.success())
}
async fn task_action(action: &str, name: &str) -> Result<bool> {
    scheduler(&[action.as_ref(), "/TN".as_ref(), name.as_ref()]).await
}
fn installed_host_matches(host: &Path) -> Result<bool> {
    let file = match latte_work_platform::fs::open_regular_file(host) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    latte_work_platform::fs::verify_private_file(&file)?;
    if file.metadata()?.len() != HOST_IMAGE.len() as u64 {
        return Ok(false);
    }
    let mut image = Vec::with_capacity(HOST_IMAGE.len());
    file.take(HOST_IMAGE.len() as u64 + 1)
        .read_to_end(&mut image)?;
    Ok(image == HOST_IMAGE)
}
async fn install(endpoint: &Endpoint, name: &str) -> Result<()> {
    let private =
        latte_work_platform::fs::PrivateDir::prepare(&endpoint.state_dir().join("daemon"))?;
    let host = private.path().join(HOST_NAME);
    // A running host may be image-locked. Reuse identical bytes on repeat install.
    if !installed_host_matches(&host)? {
        let mut staged = private.tempfile("task-host-", ".exe")?;
        staged.write_all(HOST_IMAGE)?;
        staged.flush()?;
        staged
            .persist(&host)
            .map_err(|e| e.error)
            .context("Cannot replace task host. Stop the daemon before installing a new version")?;
    }
    let mut file = private.tempfile("task-", ".xml")?;
    let desc = definition(
        &std::env::current_exe()?,
        endpoint.state_dir(),
        &host,
        &latte_work_windows_security::current_user_sid()?,
    )?;
    let bytes: Vec<_> = std::iter::once(0xfeff)
        .chain(desc.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    file.write_all(&bytes)?;
    file.flush()?;
    ensure!(
        scheduler(&[
            "/Create".as_ref(),
            "/TN".as_ref(),
            name.as_ref(),
            "/XML".as_ref(),
            file.path().as_os_str(),
            "/F".as_ref()
        ])
        .await?,
        "Task Scheduler rejected current-user registration"
    );
    Ok(())
}
async fn status(endpoint: &Endpoint) -> Result<Option<String>> {
    let stream = match endpoint.connect(Duration::from_secs(2)).await {
        Ok(s) => s,
        Err(e) if ipc::daemon_absent(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        matches!(
            endpoint.try_lock_server(),
            Err(std::fs::TryLockError::WouldBlock)
        ),
        "Server does not own its state lock"
    );
    match super::upgrade::exchange(stream, &Request::ServerStatus).await? {
        Response::ServerStatus {
            server_id,
            draining: false,
            ..
        } => Ok(Some(server_id)),
        _ => bail!("Server is draining or returned an incompatible status"),
    }
}
async fn start(endpoint: &Endpoint) -> Result<()> {
    if status(endpoint).await?.is_some() {
        return Ok(());
    }
    match endpoint.try_lock_server() {
        Ok(lock) => {
            drop(lock);
            let name = task_name(endpoint)?;
            ensure!(
                task_action("/Query", &name).await? && task_action("/Run", &name).await?,
                "{SETUP}"
            );
        }
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(e) => return Err(e.into()),
    }
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if status(endpoint).await?.is_some() {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .context(SETUP)??;
    Ok(())
}
pub(super) async fn connect_remote(endpoint: &Endpoint) -> Result<Stream> {
    match endpoint.connect(Duration::from_secs(2)).await {
        Ok(s) => Ok(s),
        Err(e) if ipc::daemon_absent(&e) => {
            start(endpoint).await?;
            Ok(endpoint.connect(Duration::from_secs(2)).await?)
        }
        Err(e) => Err(e.into()),
    }
}
pub(super) async fn run(args: &[OsString]) -> Result<()> {
    let (action, path) = parse(args)?;
    let endpoint = Endpoint::prepare(&super::prepare_dir(&path)?)?;
    let name = task_name(&endpoint)?;
    match action {
        "install" => install(&endpoint, &name).await?,
        "uninstall" => ensure!(
            scheduler(&[
                "/Delete".as_ref(),
                "/TN".as_ref(),
                name.as_ref(),
                "/F".as_ref()
            ])
            .await?,
            "Cannot unregister current-user task {name}"
        ),
        "start" => start(&endpoint).await?,
        "status" => {
            let registered = task_action("/Query", &name).await?;
            let server_id = status(&endpoint).await?;
            println!(
                "{}",
                serde_json::json!({"task":name,"registration":if registered{"registered"}else{"absent_or_unavailable"},"reachable":server_id.is_some(),"server_id":server_id})
            );
        }
        "stop" => {
            let Some(server_id) = status(&endpoint).await? else {
                let _lock=endpoint.try_lock_server().context("Server lock is held but its control pipe is unavailable; retry stop after startup")?;
                return Ok(());
            };
            {
                let stream = endpoint.connect(Duration::from_secs(2)).await?;
                match super::upgrade::exchange(stream, &Request::PrepareUpgrade { server_id })
                    .await?
                {
                    Response::UpgradeReady => {}
                    Response::Error { message, .. } => bail!("{message}"),
                    _ => bail!("Unexpected shutdown response"),
                };
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    match endpoint.try_lock_server() {
                        Ok(_) => break,
                        Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
                            tokio::time::sleep(Duration::from_millis(100)).await
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn daemon_parser_and_user_task_xml_preserve_paths() {
        let path = Path::new(r"C:\space & unicode 工具\state");
        assert_eq!(
            parse(&["start".into(), "--state-dir".into(), path.into()]).unwrap(),
            ("start", path.to_owned())
        );
        assert!(parse(&["delete-all".into()]).is_err());
        assert!(parse(&["start".into(), "--state-dir".into()]).is_err());
        let desc = definition(
            Path::new(r"C:\Program Files\latte-continue-server.exe"),
            path,
            Path::new(r"C:\state\daemon\continue-task-host.exe"),
            "S-1-5-21-100",
        )
        .unwrap();
        assert!(desc.contains(
            r#""C:\Program Files\latte-continue-server.exe" "C:\space &amp; unicode 工具\state""#
        ));
        assert!(desc.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert_eq!(quoted(Path::new("C:\\")).unwrap(), "\"C:\\\\\"");
    }
    #[tokio::test]
    async fn status_of_isolated_empty_endpoint_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoint::prepare(&super::super::prepare_dir(dir.path()).unwrap()).unwrap();
        assert!(status(&ep).await.unwrap().is_none());
    }
}
