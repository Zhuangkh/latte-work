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
    latte_work_platform::paths::absolute(exe)?;
    let host = crate::agent_environment::cli_path(host);
    let args = format!(
        "{} {}",
        quoted(&crate::agent_environment::cli_path(exe))?,
        quoted(&crate::agent_environment::cli_path(state))?
    );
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
struct DaemonStatus {
    stream: Stream,
    server_id: String,
    draining: bool,
}
fn transient_status_io(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    ipc::daemon_absent(error)
        || matches!(
            error.kind(),
            TimedOut
                | UnexpectedEof
                | BrokenPipe
                | ConnectionReset
                | ConnectionAborted
                | NotConnected
        )
}
async fn status(endpoint: &Endpoint) -> Result<Option<DaemonStatus>> {
    let mut stream = match endpoint.connect(Duration::from_secs(2)).await {
        Ok(s) => s,
        Err(e) if transient_status_io(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // A retiring responder may have closed between connect and the lock check.
    // Keep a free lock through the probe so a replacement cannot answer for it.
    let free_lock = match endpoint.try_lock_server() {
        Err(std::fs::TryLockError::WouldBlock) => None,
        Ok(lock) => Some(lock),
        Err(e) => return Err(e.into()),
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_util::codec::{Framed, LinesCodec, LinesCodecError};
    let request = serde_json::to_string(&Request::ServerStatus)?;
    let probe = async {
        let mut frames = Framed::new(&mut stream, LinesCodec::new_with_max_length(4096));
        frames.send(request).await?;
        frames.next().await.transpose()
    };
    let line = match tokio::time::timeout(Duration::from_secs(3), probe).await {
        Ok(Ok(Some(line))) => line,
        Err(_) | Ok(Ok(None)) => return Ok(None),
        Ok(Err(LinesCodecError::Io(e))) if transient_status_io(&e) => return Ok(None),
        Ok(Err(e)) => return Err(e.into()),
    };
    ensure!(free_lock.is_none(), "Server does not own its state lock");
    match serde_json::from_str(&line)? {
        Response::ServerStatus {
            server_id,
            draining,
            ..
        } => Ok(Some(DaemonStatus {
            stream,
            server_id,
            draining,
        })),
        _ => bail!("Incompatible server status"),
    }
}
async fn start_with(
    endpoint: &Endpoint,
    run_task: impl AsyncFnOnce() -> Result<()>,
) -> Result<Stream> {
    tokio::time::timeout(Duration::from_secs(12), async {
        let mut launch = Some(run_task);
        loop {
            if let Some(DaemonStatus {
                stream,
                draining: false,
                ..
            }) = status(endpoint).await?
            {
                return Ok::<_, anyhow::Error>(stream);
            }
            if launch.is_some() {
                match endpoint.try_lock_server() {
                    Ok(lock) => {
                        drop(lock);
                        if let Some(run) = launch.take() {
                            run().await?;
                        }
                    }
                    Err(std::fs::TryLockError::WouldBlock) => (),
                    Err(e) => return Err(e.into()),
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .context(SETUP)?
}
pub(super) async fn connect_remote(endpoint: &Endpoint) -> Result<Stream> {
    start_with(endpoint, async || {
        let name = task_name(endpoint)?;
        ensure!(
            task_action("/Query", &name).await? && task_action("/Run", &name).await?,
            "{SETUP}"
        );
        Ok(())
    })
    .await
}
fn status_json(name: &str, registered: bool, status: Option<&DaemonStatus>) -> serde_json::Value {
    serde_json::json!({
        "task": name,
        "registration": if registered { "registered" } else { "absent_or_unavailable" },
        "reachable": status.is_some(),
        "server_id": status.map(|s| &s.server_id),
        "draining": status.map(|s| s.draining),
    })
}
async fn wait_stopped(endpoint: &Endpoint) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match endpoint.try_lock_server() {
            Ok(_) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(e) => return Err(e.into()),
        }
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
        "start" => drop(connect_remote(&endpoint).await?),
        "status" => {
            let registered = task_action("/Query", &name).await?;
            let state = status(&endpoint).await?;
            println!("{}", status_json(&name, registered, state.as_ref()));
        }
        "stop" => {
            if let Some(DaemonStatus {
                stream,
                server_id,
                draining: false,
            }) = status(&endpoint).await?
            {
                match super::upgrade::exchange(stream, &Request::PrepareUpgrade { server_id })
                    .await?
                {
                    Response::UpgradeReady => (),
                    Response::Error { message, .. } => bail!("{message}"),
                    _ => bail!("Unexpected shutdown response"),
                }
            }
            wait_stopped(&endpoint).await?;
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
        let verbatim = definition(
            Path::new(r"\\?\C:\Program Files\latte-continue-server.exe"),
            Path::new(r"\\?\C:\space & unicode 工具\state"),
            Path::new(r"\\?\C:\state\daemon\continue-task-host.exe"),
            "S-1-5-21-100",
        )
        .unwrap();
        assert_eq!(verbatim, desc);
        for unc in [
            r"\\host\share\latte-continue-server.exe",
            r"\\?\UNC\host\share\latte-continue-server.exe",
        ] {
            assert!(definition(Path::new(unc), path, path, "sid").is_err());
        }
        assert!(desc.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert_eq!(quoted(Path::new("C:\\")).unwrap(), "\"C:\\\\\"");
    }
    async fn answer_status(listener: &ipc::Listener, draining: bool) {
        use futures_util::StreamExt;
        use tokio::io::AsyncWriteExt;
        use tokio_util::codec::{FramedRead, LinesCodec};
        let (reader, mut writer) = listener.accept().await.unwrap().into_split();
        let line = FramedRead::new(reader, LinesCodec::new_with_max_length(4096))
            .next()
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            serde_json::from_str(&line).unwrap(),
            Request::ServerStatus
        ));
        let mut response = serde_json::to_vec(&Response::ServerStatus {
            server_id: "fixture".into(),
            build_id: "build".into(),
            draining,
        })
        .unwrap();
        response.push(b'\n');
        writer.write_all(&response).await.unwrap();
    }

    #[tokio::test]
    async fn start_retries_closed_and_draining_probes_then_runs_one_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoint::prepare(&super::super::prepare_dir(dir.path()).unwrap()).unwrap();
        let old = ep.bind().await.unwrap();
        let drain = async {
            drop(old.accept().await.unwrap());
            answer_status(&old, true).await;
            drop(old);
        };
        let (launch, launched) = tokio::sync::oneshot::channel();
        let replace = async {
            launched.await.unwrap();
            let new = ep.bind().await.unwrap();
            answer_status(&new, false).await;
        };
        let start = start_with(&ep, async move || {
            launch.send(()).unwrap();
            Ok(())
        });
        let ((), (), result) = tokio::join!(drain, replace, start);
        result.unwrap();
    }

    #[tokio::test]
    async fn draining_status_is_reported_and_stop_waits_for_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoint::prepare(&super::super::prepare_dir(dir.path()).unwrap()).unwrap();
        let listener = ep.bind().await.unwrap();
        let (state, ()) = tokio::join!(status(&ep), answer_status(&listener, true));
        let value = status_json("test", true, state.unwrap().as_ref());
        assert_eq!(value["draining"], true);
        assert_eq!(value["reachable"], true);
        assert_eq!(value["server_id"], "fixture");
        let stopped = wait_stopped(&ep);
        tokio::pin!(stopped);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut stopped)
                .await
                .is_err()
        );
        drop(listener);
        tokio::time::timeout(Duration::from_secs(2), stopped)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn status_of_isolated_empty_endpoint_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoint::prepare(&super::super::prepare_dir(dir.path()).unwrap()).unwrap();
        assert!(status(&ep).await.unwrap().is_none());
    }
}
