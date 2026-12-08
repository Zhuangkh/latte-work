use latte_work_platform::process::PreparedCommand;
use std::{collections::BTreeMap, ffi::OsString};

pub(super) async fn capture_default() -> anyhow::Result<BTreeMap<OsString, OsString>> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
    };
    fn key(hive: RegKey, path: &str) -> std::io::Result<Option<RegKey>> {
        match hive.open_subkey(path) {
            Ok(key) => Ok(Some(key)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    let machine = key(
        RegKey::predef(HKEY_LOCAL_MACHINE),
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    )?;
    let user = key(RegKey::predef(HKEY_CURRENT_USER), "Environment")?;
    let get = |key: &Option<RegKey>, name: &str| key.as_ref()?.get_value::<String, _>(name).ok();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let paths = [get(&machine, "Path"), get(&user, "Path")];
    let merged = merge_path(&inherited, paths.into_iter().flatten(), |name| {
        std::env::var(name)
            .ok()
            .or_else(|| get(&user, name))
            .or_else(|| get(&machine, name))
    })?;
    Ok(BTreeMap::from([("PATH".into(), merged)]))
}
// Expand one registry directory at a time. Unknown variables, cycles and
// multi-directory substitutions cannot introduce a new search location.
fn expand_path(value: &str, lookup: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut expanded = value.to_owned();
    for _ in 0..16 {
        let Some(start) = expanded.find('%') else {
            return Some(expanded);
        };
        let end = start + 1 + expanded[start + 1..].find('%')?;
        let name = &expanded[start + 1..end];
        if name.is_empty() || name.eq_ignore_ascii_case("PATH") {
            return None;
        }
        let replacement = lookup(name)?;
        if replacement.contains(';') || expanded.len() + replacement.len() > 32767 {
            return None;
        }
        expanded.replace_range(start..=end, &replacement);
    }
    None
}
fn merge_path(
    inherited: &std::ffi::OsStr,
    registry: impl Iterator<Item = String>,
    lookup: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<OsString> {
    let mut paths: Vec<_> = std::env::split_paths(inherited)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for value in registry {
        for part in std::env::split_paths(&value) {
            if let Some(expanded) = part.to_str().and_then(|p| expand_path(p, &lookup)) {
                let p = std::path::PathBuf::from(expanded);
                if p.is_absolute() {
                    paths.push(p);
                }
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    paths.retain(|p| {
        seen.insert(
            p.components()
                .collect::<std::path::PathBuf>()
                .to_string_lossy()
                .to_lowercase(),
        )
    });
    Ok(std::env::join_paths(paths)?)
}

// Resolve explicit PATH entries against the child's cwd before searching. Never
// hand an unresolved bare name back to CreateProcess for a second lookup.
fn resolve(
    binary: &std::path::Path,
    paths: Option<&std::ffi::OsStr>,
    cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if binary.is_absolute() || binary.components().count() > 1 {
        let path = cwd.join(binary);
        if !path.is_absolute() {
            return None;
        }
        if path.is_file() {
            return Some(path);
        }
        return which::which_in_global(&path, None::<&std::ffi::OsStr>)
            .ok()?
            .next();
    }
    let paths = std::env::split_paths(paths?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| cwd.join(dir))
        .filter(|dir| dir.is_absolute());
    which::which_in_global(binary, Some(std::env::join_paths(paths).ok()?))
        .ok()?
        .next()
}

fn interpreter(
    name: &str,
    shim: &std::path::Path,
    paths: Option<&std::ffi::OsStr>,
    cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let name = std::path::Path::new(name);
    resolve(name, paths, cwd).or_else(|| {
        if !shim.is_absolute() {
            return None;
        }
        resolve(
            name,
            crate::agent_environment::variable("PATH").as_deref(),
            cwd,
        )
    })
}

fn cursor_script(launcher: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = launcher.file_stem()?;
    if !stem.eq_ignore_ascii_case("cursor-agent") && !stem.eq_ignore_ascii_case("agent") {
        return None;
    }
    let script = launcher.with_extension("ps1");
    script.is_file().then_some(script)
}

pub(crate) fn missing_cursor_pwsh(
    launcher: &std::path::Path,
    cwd: &std::path::Path,
    environment: &latte_work_protocol::AgentEnvironment,
) -> bool {
    cursor_script(launcher).is_some()
        && interpreter(
            "pwsh.exe",
            launcher,
            crate::agent_environment::configured_variable("PATH", environment).as_deref(),
            cwd,
        )
        .is_none()
}

/// Resolve package-manager entrypoints as structured native argv. Shell shims
/// themselves are never interpreted; their package's declared bin is authoritative.
pub(super) fn command_in(
    binary: &std::ffi::OsStr,
    paths: Option<&std::ffi::OsStr>,
    cwd: &std::path::Path,
) -> PreparedCommand {
    let path = std::path::Path::new(binary);
    let Some(resolved) = resolve(path, paths, cwd) else {
        // An explicit missing path is safe to pass through for its OS error.
        return tokio::process::Command::new(if path.is_absolute() {
            binary
        } else {
            std::ffi::OsStr::new("")
        })
        .into();
    };
    let extension = resolved
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if !["cmd", "bat", "ps1"]
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return tokio::process::Command::new(resolved).into();
    }
    let Some(name) = resolved.file_stem().and_then(|name| name.to_str()) else {
        return tokio::process::Command::new(resolved).into();
    };
    let Some(directory) = resolved.parent() else {
        return tokio::process::Command::new(resolved).into();
    };
    if name.eq_ignore_ascii_case("claude") {
        let sibling = directory.join("claude.exe");
        if sibling.is_file() {
            return tokio::process::Command::new(sibling).into();
        }
    }
    if let Some(entrypoint) = package_entrypoint(directory, name) {
        if entrypoint
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return tokio::process::Command::new(entrypoint).into();
        }
        if entrypoint.extension().is_some_and(|ext| {
            ["js", "mjs", "cjs"]
                .iter()
                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
        }) || (entrypoint.extension().is_none() && node_shebang(&entrypoint))
        {
            let node = directory.join("node.exe");
            let node = if node.is_file() {
                Some(node)
            } else {
                interpreter("node.exe", path, paths, cwd)
            };
            if let Some(node) = node {
                let mut command = tokio::process::Command::new(node);
                command.arg(cli_path(&entrypoint));
                return command.into();
            }
        }
    }
    // Official TRAE CLI 2.0 aliases wrap the sibling native traex.exe.
    // https://trae.cn/trae-cli/install_v2.ps1
    if ["traex", "traecli", "trae-cli", "trae-agent", "ta", "coco"]
        .iter()
        .any(|alias| name.eq_ignore_ascii_case(alias))
    {
        let native = directory.join("traex.exe");
        if native.is_file() {
            return tokio::process::Command::new(native).into();
        }
    }
    // Cursor's official Windows package ships PowerShell launchers as well as
    // optional native launchers. Let PowerShell execute its own script contract
    // via -File and separate argv; never compose a -Command/cmd shell expression.
    // https://cursor.com/install?win32=true
    if let Some(script) = cursor_script(&resolved)
        && let Some(pwsh) = interpreter("pwsh.exe", path, paths, cwd)
        && let Ok(prepared) = powershell(pwsh, &script)
    {
        return prepared;
    }
    // ManagedChild reports unsupported when a shim has no native package entry.
    tokio::process::Command::new(resolved).into()
}

fn powershell(
    pwsh: std::path::PathBuf,
    target: &std::path::Path,
) -> std::io::Result<PreparedCommand> {
    use std::io::Write;
    let root = tempfile::Builder::new().prefix("latte-cli-").tempdir()?;
    let private = latte_work_platform::fs::PrivateDir::prepare(&root.path().join("launch"))?;
    let mut file = private.tempfile("bootstrap-", ".ps1")?;
    file.write_all(include_bytes!("bootstrap.ps1"))?;
    file.flush()?;
    let (file, path) = file.keep().map_err(|error| error.error)?;
    drop(file);
    let mut command = tokio::process::Command::new(pwsh);
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(path)
        .arg(target);
    Ok(PreparedCommand::retaining(command, root))
}

/// Native agents consume ordinary DOS/UNC spelling. Keep the namespace prefix
/// for components (such as a trailing dot) whose Win32 meaning would change.
pub(crate) fn cli_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Prefix};
    let ordinary = |name: &std::ffi::OsStr| {
        latte_work_platform::paths::file_name(&name.to_string_lossy()).is_ok()
    };
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return path.to_owned();
    };
    let (skip, unc) = match prefix.kind() {
        Prefix::VerbatimDisk(_) => (4, false),
        Prefix::VerbatimUNC(server, share) if ordinary(server) && ordinary(share) => (8, true),
        _ => return path.to_owned(),
    };
    if !parts.all(|part| match part {
        Component::RootDir => true,
        Component::Normal(name) => ordinary(name),
        _ => false,
    }) {
        return path.to_owned();
    }
    let mut units = Vec::new();
    if unc {
        units.extend([u16::from(b'\\'); 2]);
    }
    units.extend(path.as_os_str().encode_wide().skip(skip));
    OsString::from_wide(&units).into()
}

fn node_shebang(path: &std::path::Path) -> bool {
    use std::io::{BufRead, BufReader, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = Vec::new();
    if BufReader::new(file.take(256))
        .read_until(b'\n', &mut header)
        .is_err()
        || !header.ends_with(b"\n")
    {
        return false;
    }
    let Some(line) = std::str::from_utf8(&header)
        .ok()
        .and_then(|line| line.strip_prefix("#!"))
    else {
        return false;
    };
    let mut words = line.split_ascii_whitespace();
    match words.next().and_then(|word| word.rsplit('/').next()) {
        Some("node") => true,
        Some("env") => words.next() == Some("node"),
        _ => false,
    }
}

fn package_entrypoint(directory: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    use std::io::Read;
    let modules = directory.join("node_modules");
    let mut packages = Vec::new();
    for entry in std::fs::read_dir(&modules).ok()?.take(256).flatten() {
        if entry.file_name().to_string_lossy().starts_with('@') {
            if let Ok(children) = std::fs::read_dir(entry.path()) {
                packages.extend(children.take(256).flatten().map(|child| child.path()));
            }
        } else {
            packages.push(entry.path());
        }
        if packages.len() > 512 {
            return None;
        }
    }
    let mut found = None;
    for package in packages {
        let Ok(file) = std::fs::File::open(package.join("package.json")) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(64 * 1024 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > 64 * 1024 {
            continue;
        }
        let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let bin = &manifest["bin"];
        let relative = if let Some(path) = bin
            .as_object()
            .and_then(|bins| bins.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)))
            .and_then(|(_, value)| value.as_str())
        {
            Some(path)
        } else if manifest["name"]
            .as_str()
            .and_then(|id| id.rsplit('/').next())
            .is_some_and(|id| id.eq_ignore_ascii_case(name))
        {
            bin.as_str()
        } else {
            None
        };
        let Some(relative) = relative else {
            continue;
        };
        let Ok(root) = package.canonicalize() else {
            continue;
        };
        let Ok(target) = package.join(relative).canonicalize() else {
            continue;
        };
        if !target.starts_with(root) || !target.is_file() {
            continue;
        }
        if found.is_some() {
            return None;
        } // Do not select an ambiguous package.
        found = Some(target);
    }
    found
}

#[cfg(test)]
fn command(binary: &std::ffi::OsStr) -> PreparedCommand {
    crate::agent_environment::command(binary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_path_refresh_preserves_order_expands_variables_and_skips_cycles() {
        let merged = merge_path(
            r"C:\bin;D:\old".as_ref(),
            [
                r"c:\BIN;%TOOLS%\bin;rel;%CYCLE%".into(),
                r"D:\user;%MISSING%;%PATH%".into(),
            ]
            .into_iter(),
            |name| match name {
                "TOOLS" => Some(r"C:\tools".into()),
                "CYCLE" => Some("%CYCLE%".into()),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(merged, r"C:\bin;D:\old;C:\tools\bin;D:\user");
    }
    #[test]
    fn configured_lookup_excludes_implicit_project_cwd_and_pins_shim_interpreters() {
        use crate::agent_environment::{configured_command, variable};
        use latte_work_protocol::AgentEnvironment;
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let tools = root.path().join("tools");
        let session_bin = root.path().join("session-bin");
        for dir in [&project, &tools, &session_bin] {
            std::fs::create_dir(dir).unwrap();
        }
        for exe in ["node.exe", "pwsh.exe", "codex.exe"] {
            std::fs::write(project.join(exe), []).unwrap();
        }
        let session_path = AgentEnvironment(BTreeMap::from([(
            "Path".into(),
            session_bin.to_str().unwrap().into(),
        )]));
        let prepare =
            |name: &std::path::Path| configured_command(name, Some(&project), &session_path);
        // Bare lookup must also fail closed when the only candidate is in cwd.
        let missing = prepare("codex".as_ref());
        assert!(missing.as_std().get_program().is_empty());
        std::fs::write(session_bin.join("codex.exe"), []).unwrap();
        assert_eq!(
            std::path::Path::new(prepare("codex".as_ref()).as_std().get_program()),
            session_bin.join("codex.exe")
        );

        let package = tools.join("node_modules/opencode-ai");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"bin":{"opencode":"./bin/opencode"}}"#,
        )
        .unwrap();
        std::fs::write(package.join("bin/opencode"), "#!/usr/bin/env node\n").unwrap();
        std::fs::write(tools.join("OPENCODE.CMD"), []).unwrap();
        std::fs::write(tools.join("AGENT.PS1"), []).unwrap();
        for (shim, exe) in [("OPENCODE.CMD", "node.exe"), ("AGENT.PS1", "pwsh.exe")] {
            let host = resolve(exe.as_ref(), variable("PATH").as_deref(), &project).unwrap();
            let host_launch = prepare(&tools.join(shim));
            assert_eq!(
                std::path::Path::new(host_launch.as_std().get_program()),
                host
            );
            assert!(
                host_launch
                    .as_std()
                    .get_envs()
                    .any(|(key, value)| key.eq_ignore_ascii_case("path")
                        && value == Some(session_bin.as_os_str()))
            );
            std::fs::write(session_bin.join(exe), []).unwrap();
            let launch = prepare(&tools.join(shim));
            assert_eq!(
                std::path::Path::new(launch.as_std().get_program()),
                session_bin.join(exe)
            );
        }
    }

    #[test]
    fn cli_path_presents_dos_and_unc_paths_to_native_tools() {
        for (verbatim, normal) in [
            (r"\\?\C:\目录\tool", r"C:\目录\tool"),
            (r"\\?\C:\folder.", r"\\?\C:\folder."),
            (r"\\?\UNC\server\share\tool", r"\\server\share\tool"),
        ] {
            assert_eq!(cli_path(verbatim.as_ref()), std::path::Path::new(normal));
        }
    }

    #[tokio::test]
    async fn configured_path_selects_child_executable_and_preserves_explicit_binding() {
        use latte_work_protocol::AgentEnvironment;
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("A");
        let second = root.path().join("B");
        for directory in [&first, &second] {
            std::fs::create_dir(directory).unwrap();
            std::fs::copy(
                std::env::current_exe().unwrap(),
                directory.join("codex.exe"),
            )
            .unwrap();
        }
        let record = root.path().join("executed.txt");
        let configured = AgentEnvironment(BTreeMap::from([(
            "pAtH".into(),
            second.to_string_lossy().into_owned(),
        )]));
        let relative = AgentEnvironment(BTreeMap::from([("PATH".into(), "B".into())]));
        let first_path = first.join("codex.exe");
        let mut baseline = command_in("codex".as_ref(), Some(first.as_os_str()), root.path());
        baseline.current_dir(root.path());
        let launches = [
            (baseline, first_path.clone()),
            (
                crate::agent_environment::configured_command(
                    "codex",
                    Some(root.path()),
                    &configured,
                ),
                second.join("codex.exe"),
            ),
            (
                crate::agent_environment::configured_command("codex", Some(root.path()), &relative),
                second.join("codex.exe"),
            ),
            (
                crate::agent_environment::configured_command(
                    &first_path,
                    Some(root.path()),
                    &configured,
                ),
                first_path,
            ),
        ];
        for (mut command, expected) in launches {
            command
                .args([
                    "--exact",
                    "agent_environment::backend::tests::configured_path_executable_fixture",
                    "--ignored",
                ])
                .env("LATTE_TEST_EXECUTABLE_RECORD", &record);
            let (status, output) = latte_work_platform::process::output(
                &mut command,
                std::time::Duration::from_secs(15),
                16 * 1024,
            )
            .await
            .unwrap();
            assert!(status.success(), "{}", String::from_utf8_lossy(&output));
            let actual = std::fs::read_to_string(&record).unwrap();
            assert_eq!(
                std::path::Path::new(&actual).canonicalize().unwrap(),
                expected.canonicalize().unwrap()
            );
            std::fs::remove_file(&record).unwrap();
        }
    }

    #[test]
    #[ignore = "native executable identity fixture launched by configured PATH regression"]
    fn configured_path_executable_fixture() {
        std::fs::write(
            std::env::var_os("LATTE_TEST_EXECUTABLE_RECORD").unwrap(),
            std::env::current_exe().unwrap().to_str().unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn npm_shim_launch_preserves_arguments_without_shell_evaluation() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("node_modules/fixture-cli");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"fixture-cli","bin":{"fixture-cli":"cli.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            package.join("cli.js"),
            "process.stdout.write(JSON.stringify(process.argv.slice(2)))",
        )
        .unwrap();
        std::fs::write(
            root.path().join("fixture-cli.cmd"),
            "not executable shell code",
        )
        .unwrap();
        let args = [
            "a b",
            "引号与 Unicode",
            "quotes\" and trailing\\",
            "& echo injected",
            "%PATH%",
            "$()",
            "--leading-dash",
            "line\nnext",
        ];
        let mut child = command(root.path().join("fixture-cli.cmd").as_os_str());
        child.args(args);
        let (status, bytes) = latte_work_platform::process::output(
            &mut child,
            std::time::Duration::from_secs(5),
            4096,
        )
        .await
        .unwrap();
        assert!(status.success());
        assert_eq!(serde_json::from_slice::<Vec<String>>(&bytes).unwrap(), args);
    }

    #[tokio::test]
    async fn official_cursor_powershell_launcher_preserves_argv() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("agent.cmd"), "unused shell shim").unwrap();
        std::fs::write(
            root.path().join("agent.ps1"),
            "[Console]::Out.Write((ConvertTo-Json -InputObject @($args) -Compress))",
        )
        .unwrap();
        let args = [
            "a b",
            "引号 Unicode",
            "quotes\" and trailing\\",
            "& echo injected",
            "%PATH%",
            "$()",
            "--leading-dash",
            "line\nnext",
        ];
        let mut launch = command(root.path().join("agent.cmd").as_os_str());
        let args_vec: Vec<_> = launch.as_std().get_args().collect();
        let file_flag = args_vec
            .iter()
            .position(|arg| *arg == "-File")
            .expect("PowerShell launcher must pass -File");
        let bootstrap = std::path::PathBuf::from(args_vec[file_flag + 1]);
        latte_work_platform::fs::verify_private_file(&std::fs::File::open(&bootstrap).unwrap())
            .unwrap();
        launch.args(args);
        let (status, output) = latte_work_platform::process::output(
            &mut launch,
            std::time::Duration::from_secs(5),
            4096,
        )
        .await
        .unwrap();
        assert!(
            status.success(),
            "PowerShell launcher failed: status={status}, output={:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            !bootstrap.exists(),
            "confirmed child cleanup releases its private bootstrap"
        );
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&output).unwrap_or_else(|error| panic!(
                "{error}; output={:?}",
                String::from_utf8_lossy(&output)
            )),
            args
        );
    }

    #[tokio::test]
    async fn failed_spawn_releases_the_private_bootstrap_with_the_prepared_owner() {
        let root = tempfile::tempdir().unwrap();
        let mut launch = powershell(
            root.path().join("missing-pwsh.exe"),
            &root.path().join("agent.ps1"),
        )
        .unwrap();
        let args_vec: Vec<_> = launch.as_std().get_args().collect();
        let file_flag = args_vec
            .iter()
            .position(|arg| *arg == "-File")
            .expect("PowerShell launcher must pass -File");
        let bootstrap = std::path::PathBuf::from(args_vec[file_flag + 1]);
        assert!(bootstrap.is_file());
        assert!(latte_work_platform::process::ManagedChild::spawn(&mut launch).is_err());
        assert!(
            bootstrap.exists(),
            "failed spawn leaves cleanup with its prepared owner"
        );
        drop(launch);
        assert!(!bootstrap.exists());
    }

    #[test]
    fn npm_manifest_entry_cannot_escape_its_package_or_choose_ambiguously() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("node_modules/fixture-cli");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(root.path().join("outside.js"), "").unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"bin":{"fixture":"../../outside.js"}}"#,
        )
        .unwrap();
        assert!(package_entrypoint(root.path(), "fixture").is_none());
        std::fs::write(package.join("cli.js"), "").unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"bin":{"fixture":"cli.js"}}"#,
        )
        .unwrap();
        let other = root.path().join("node_modules/another-cli");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("cli.js"), "").unwrap();
        std::fs::write(
            other.join("package.json"),
            r#"{"bin":{"fixture":"cli.js"}}"#,
        )
        .unwrap();
        assert!(package_entrypoint(root.path(), "fixture").is_none());
    }
}
