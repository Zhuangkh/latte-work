use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};
#[cfg(test)]
pub(super) const NAME: &str = "claude.exe";
pub(super) fn resolve_in(
    explicit: Option<&OsStr>,
    home: Option<&Path>,
    paths: Option<&OsStr>,
    cwd: &Path,
) -> Result<PathBuf> {
    let path = if let Some(value) = explicit {
        let path = PathBuf::from(value);
        ensure!(
            path.is_absolute() && path.is_file(),
            "LATTE_WORK_CLAUDE 必须是已安装 CLI 的绝对路径"
        );
        path
    } else {
        home.map(|p| p.join(".local/bin/claude.exe"))
            .filter(|p| p.is_file())
            .or_else(|| {
                std::env::split_paths(paths?)
                    .filter(|d| d.is_absolute())
                    .flat_map(|d| {
                        ["claude.exe", "claude.cmd", "claude.bat", "claude.ps1"].map(|n| d.join(n))
                    })
                    .find(|p| p.is_file())
            })
            .context("Agent 环境 PATH 中未找到 Claude CLI")?
    };
    let path = path.canonicalize()?;
    let ext = path.extension().unwrap_or_default();
    ensure!(
        ["exe", "cmd", "bat", "ps1"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e)),
        "不支持的 Claude CLI 启动文件"
    );
    ensure!(
        crate::agent_environment::has_native_entrypoint(&path, paths, cwd),
        "Claude 启动脚本缺少可验证的原生或 npm 入口"
    );
    Ok(path)
}
