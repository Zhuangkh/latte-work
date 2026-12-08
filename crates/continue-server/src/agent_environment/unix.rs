//! Host-local exported shell environment, shared by agent probes and launches.
//! Never mutate the multithreaded daemon's global environment or persist secrets.
use anyhow::{Context, Result, bail};
use latte_work_platform::process::ManagedChild;
use nix::unistd::{Uid, User};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const LIMIT: u64 = 512 * 1024;
pub(super) async fn capture_default() -> Result<BTreeMap<OsString, OsString>> {
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .or_else(|| {
            User::from_uid(Uid::current())
                .ok()
                .flatten()
                .map(|u| u.shell)
        });
    match shell {
        Some(shell) => capture(&shell, &[], Duration::from_secs(3)).await,
        None => Err(anyhow::anyhow!("无法确定默认 Shell")),
    }
}

fn shell_args(name: &str) -> &'static [&'static str] {
    if name == "fish" {
        &["-ilc"]
    } else {
        &["-il", "+m", "-c"]
    }
}

async fn capture(
    shell: &Path,
    overrides: &[(OsString, OsString)],
    timeout: Duration,
) -> Result<BTreeMap<OsString, OsString>> {
    let name = shell
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    if !matches!(name, "zsh" | "bash" | "sh" | "dash" | "fish") {
        bail!("默认 Shell 尚不支持环境采集");
    }
    let marker = format!("LATTE_ENV_{}", uuid::Uuid::new_v4().simple());
    let script = format!("/usr/bin/printf '\\0{marker}\\0'; exec /usr/bin/env -0");
    let mut command = Command::new(shell);
    command
        .args(shell_args(name))
        .arg(script)
        .envs(overrides.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(home) = std::env::var_os("HOME") {
        command.current_dir(home);
    }
    let mut child = ManagedChild::spawn(&mut command).context("无法启动默认 Shell")?;
    let mut stdout = child
        .stdout
        .take()
        .context("Shell 无输出管道")?
        .take(LIMIT + 1);
    let result = tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        stdout
            .read_to_end(&mut bytes)
            .await
            .context("读取 Shell 环境失败")?;
        if bytes.len() as u64 > LIMIT {
            bail!("Shell 输出超出限制");
        }
        if !child.wait().await?.success() {
            bail!("Shell 初始化失败");
        }
        parse(&bytes, &marker)
    })
    .await;
    child
        .close(Duration::ZERO)
        .await
        .context("Shell 进程清理失败")?;
    result.context("Shell 初始化超时")?
}

fn parse(bytes: &[u8], marker: &str) -> Result<BTreeMap<OsString, OsString>> {
    let boundary = format!("\0{marker}\0");
    let start = bytes
        .windows(boundary.len())
        .position(|w| w == boundary.as_bytes())
        .context("Shell 未返回环境快照")?
        + boundary.len();
    let mut env = BTreeMap::new();
    for entry in bytes[start..].split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let equal = entry
            .iter()
            .position(|b| *b == b'=')
            .context("Shell 环境格式无效")?;
        let key = &entry[..equal];
        if key.is_empty() || !key.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            continue;
        }
        let name = std::str::from_utf8(key)?;
        // Keep host identity, cwd, and the daemon's explicit controls authoritative.
        if matches!(
            name,
            "HOME" | "USER" | "LOGNAME" | "SHELL" | "PWD" | "OLDPWD" | "SHLVL" | "_"
        ) || name.starts_with("CONTINUE_")
            || name.starts_with("LATTE_WORK_")
        {
            continue;
        }
        env.insert(
            OsString::from_vec(key.to_vec()),
            OsString::from_vec(entry[equal + 1..].to_vec()),
        );
    }
    if !env.contains_key(std::ffi::OsStr::new("PATH")) {
        bail!("Shell 未返回 PATH");
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_capture_disables_job_control_for_posix_shells() {
        for name in ["sh", "bash", "dash", "zsh"] {
            assert_eq!(super::shell_args(name), ["-il", "+m", "-c"]);
        }
        assert_eq!(super::shell_args("fish"), ["-ilc"]);
    }
    use super::*;
    #[test]
    fn parses_exported_values_without_banner_or_host_controls() {
        let env = parse(b"welcome\n\0test\0PATH=/custom/bin\0MULTI=a\nb=c\0HOME=/other\0LATTE_WORK_CLAUDE=bad\0", "test").unwrap();
        assert_eq!(env[std::ffi::OsStr::new("MULTI")], "a\nb=c");
        assert!(!env.contains_key(std::ffi::OsStr::new("HOME")));
        assert!(!env.contains_key(std::ffi::OsStr::new("LATTE_WORK_CLAUDE")));
        assert!(parse(b"banner only", "test").is_err());
    }
    #[tokio::test]
    async fn loads_real_zsh_login_and_interactive_exports() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".zprofile"),
            "export LATTE_TEST_PROFILE='profile value'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".zshrc"),
            "echo banner\nexport LATTE_TEST_RC='rc value'\nexport PATH=/custom/bin:$PATH\n",
        )
        .unwrap();
        let env = capture(
            Path::new("/bin/zsh"),
            &[("ZDOTDIR".into(), dir.path().into())],
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(
            env[std::ffi::OsStr::new("LATTE_TEST_PROFILE")],
            "profile value"
        );
        assert_eq!(env[std::ffi::OsStr::new("LATTE_TEST_RC")], "rc value");
        assert!(
            env[std::ffi::OsStr::new("PATH")]
                .to_string_lossy()
                .starts_with("/custom/bin:")
        );
    }
    #[tokio::test]
    async fn hung_shell_is_bounded() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("bash");
        std::fs::write(&shell, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            capture(&shell, &[], Duration::from_millis(100))
                .await
                .unwrap_err()
                .to_string()
                .contains("超时")
        );
    }
}
