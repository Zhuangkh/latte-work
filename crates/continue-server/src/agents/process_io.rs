//! Diagnostics draining for child-process pipes.

use anyhow::{Context, Result, bail};
use std::{process::ExitStatus, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};

pub(crate) const REAP_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Wait for a metadata child to exit without reaping it.
///
/// Keeping the child unreaped preserves the safety of its process-group ID for
/// the subsequent group cleanup. The caller wraps this in the probe timeout.
#[cfg(unix)]
pub(crate) async fn wait_for_exit_without_reaping(pid: i32) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

        let pid = Pid::from_raw(pid).context("元数据进程 PID 无效")?;
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        loop {
            match waitid(WaitId::Pid(pid), options) {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => {}
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error).context("等待元数据进程退出失败"),
            }
            tokio::time::sleep(WAIT_POLL_INTERVAL).await;
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        Ok(())
    }
}

/// Drain a pipe to EOF while retaining only a bounded prefix for diagnostics.
///
/// Continuing to read after the retention limit prevents a verbose child from
/// blocking on a full stderr pipe during an RPC probe.
pub(crate) async fn drain_bounded<R>(mut reader: R, limit: usize) -> Vec<u8>
where
    R: AsyncRead + Unpin,
{
    let mut retained = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => break,
        };
        let remaining = limit.saturating_sub(retained.len());
        if remaining > 0 {
            retained.extend_from_slice(&chunk[..read.min(remaining)]);
        }
    }
    retained
}

/// Close the entire Job, even if the root has already exited.
#[cfg(windows)]
pub(crate) async fn reap_child(
    group: &mut crate::runtime::Group,
    timeout: Duration,
) -> Result<ExitStatus> {
    tokio::time::timeout(timeout, group.child.close(Duration::ZERO))
        .await
        .context("元数据进程回收超时")??;
    // ManagedChild::close already waited for the root. Tokio caches its status.
    Ok(group.child.wait().await?)
}

/// Kill and reap a metadata child without waiting for its descendants' pipes.
#[cfg(unix)]
pub(crate) async fn reap_child(
    group: &mut crate::runtime::Group,
    timeout: Duration,
) -> Result<ExitStatus> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut wait_error = None;
    loop {
        // The caller must not wait for the child before this cleanup. Once it
        // has been reaped, its numeric PID/PGID is no longer safe to signal.
        if group.child.id().is_none() {
            bail!("元数据进程已被提前回收，无法安全清理进程组");
        }
        // Keep the child unreaped while signalling: its PID/PGID cannot be
        // reused until try_wait returns Some. Repeated signals also catch a
        // descendant forked just before the previous SIGKILL was delivered.
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(group.pid),
            nix::sys::signal::Signal::SIGKILL,
        );
        match group.child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => {
                wait_error = Some(error);
                break;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(WAIT_POLL_INTERVAL).await;
    }
    let _ = group.child.start_kill();
    if let Some(error) = wait_error {
        return Err(error).context("元数据进程回收失败");
    }
    bail!("元数据进程回收超时")
}

/// Kill and reap a metadata child, then bound the wait for its stderr pipe.
pub(crate) async fn reap_probe(
    group: &mut crate::runtime::Group,
    mut stderr_task: tokio::task::JoinHandle<Vec<u8>>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    if let Err(error) = reap_child(group, timeout).await {
        stderr_task.abort();
        let _ = stderr_task.await;
        return Err(error);
    }
    match tokio::time::timeout(timeout, &mut stderr_task).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(error)) => Err(error).context("元数据 stderr 读取任务失败"),
        Err(_) => {
            stderr_task.abort();
            let _ = stderr_task.await;
            bail!("stderr 读取回收超时");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn continues_draining_after_retained_prefix_is_full() {
        let (mut writer, reader) = tokio::io::duplex(32);
        let task = tokio::spawn(drain_bounded(reader, 8));
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            writer.write_all(b"retained-and-discarded").await.unwrap();
            drop(writer);
        })
        .await
        .expect("writer should not block after retention is full");
        let retained = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained, b"retained");
    }
}
