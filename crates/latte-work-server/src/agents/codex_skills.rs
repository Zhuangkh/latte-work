//! Read-only Codex skill lookup matching Codex CLI's scope ordering and `[[skills.config]]` rules.
use anyhow::{Result, bail};
use latte_work_protocol::{AgentEnvironment, SkillInfo};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Read,
    path::{Path, PathBuf},
};

const CONFIG_FILE_LIMIT: u64 = 256 * 1024;
const SKILL_FILE_LIMIT: u64 = 256 * 1024;
const PLUGIN_MANIFEST_LIMIT: usize = 64 * 1024;
const DIR_SCAN_CEILING: usize = 4096;
const DIR_ENTRY_LIMIT: usize = 512;
const WALK_DIR_LIMIT: usize = 2048;
const WALK_DEPTH_LIMIT: usize = 6;

#[derive(Debug, Clone)]
pub(super) struct SkillConfigRule {
    path: Option<PathBuf>,
    name: Option<String>,
    enabled: bool,
}

impl SkillConfigRule {
    fn matches(&self, skill_md: &Path, info_name: &str) -> bool {
        match (&self.path, &self.name) {
            (Some(rule_path), Some(rule_name)) => rule_path == skill_md && rule_name == info_name,
            (Some(rule_path), None) => rule_path == skill_md,
            (None, Some(rule_name)) => rule_name == info_name,
            (None, None) => false,
        }
    }
}

fn is_skill_enabled(rules: &[SkillConfigRule], skill_md: &Path, info_name: &str) -> bool {
    let mut enabled = true;
    for rule in rules {
        if rule.matches(skill_md, info_name) {
            enabled = rule.enabled;
        }
    }
    enabled
}

pub(super) fn is_valid_lookup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
}

fn is_valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
}

fn effective_command_name<'a>(
    raw_name: &'a super::claude_skills::FrontmatterField,
    canonical_slug: &'a str,
) -> Option<&'a str> {
    match raw_name {
        super::claude_skills::FrontmatterField::Invalid => None,
        super::claude_skills::FrontmatterField::MissingOrNull => {
            is_valid_command_name(canonical_slug).then_some(canonical_slug)
        }
        super::claude_skills::FrontmatterField::Scalar(name) => {
            if name.is_empty() {
                is_valid_command_name(canonical_slug).then_some(canonical_slug)
            } else {
                is_valid_command_name(name).then_some(name.as_str())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn capture(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeSkillEntry {
    pub path: String,
    pub plugin_id: Option<String>,
    pub scope: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedSkillPath {
    pub(crate) entry: NativeSkillEntry,
    pub(crate) stamp: Option<FileStamp>,
}

#[derive(Clone, PartialEq, Eq)]
struct CommandSkillScope {
    agent: String,
    project_path: PathBuf,
    environment: AgentEnvironment,
}

struct CachedSkillCatalog {
    scope: CommandSkillScope,
    git_head: Option<Vec<u8>>,
    paths: HashMap<String, CachedSkillPath>,
}

#[derive(Default)]
pub struct CommandSkillCache {
    entries: VecDeque<CachedSkillCatalog>,
}

impl CommandSkillCache {
    const CAPACITY: usize = 64;

    pub(crate) fn record_blocking(
        cache: &std::sync::Mutex<Self>,
        agent: &str,
        project_path: &Path,
        environment: &AgentEnvironment,
        raw_paths: HashMap<String, NativeSkillEntry>,
    ) {
        let normalized = project_path
            .canonicalize()
            .unwrap_or_else(|_| project_path.to_path_buf());
        let git_head = git_head_snapshot(&normalized);
        let paths = raw_paths
            .into_iter()
            .map(|(name, entry)| {
                let stamp = FileStamp::capture(Path::new(&entry.path));
                (name, CachedSkillPath { entry, stamp })
            })
            .collect();
        let scope = CommandSkillScope {
            agent: agent.to_owned(),
            project_path: normalized,
            environment: environment.clone(),
        };
        if let Ok(mut guard) = cache.lock() {
            guard.entries.retain(|entry| entry.scope != scope);
            if guard.entries.len() >= Self::CAPACITY {
                guard.entries.pop_front();
            }
            guard.entries.push_back(CachedSkillCatalog {
                scope,
                git_head,
                paths,
            });
        }
    }

    pub(crate) fn lookup_blocking(
        cache: &std::sync::Mutex<Self>,
        agent: &str,
        project_path: &Path,
        environment: &AgentEnvironment,
        name: &str,
    ) -> Option<CachedSkillPath> {
        let normalized = project_path
            .canonicalize()
            .unwrap_or_else(|_| project_path.to_path_buf());
        let current_head = git_head_snapshot(&normalized);
        let mut guard = cache.lock().ok()?;
        let idx = guard.entries.iter().rposition(|entry| {
            entry.scope.agent == agent
                && entry.scope.project_path == normalized
                && &entry.scope.environment == environment
        })?;
        if guard.entries[idx].git_head != current_head {
            guard.entries.remove(idx);
            return None;
        }
        guard.entries[idx].paths.get(name).cloned()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn read_bounded_bytes(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut buf).ok()?;
    (buf.len() <= limit).then_some(buf)
}

fn git_head_snapshot(project: &Path) -> Option<Vec<u8>> {
    let mut dot_git_pair = None;
    for ancestor in project.ancestors().take(32) {
        let candidate = ancestor.join(".git");
        if candidate.exists() {
            dot_git_pair = Some((ancestor, candidate));
            break;
        }
    }
    let (repo_root, dot_git) = dot_git_pair?;
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let raw = String::from_utf8(read_bounded_bytes(&dot_git, 4096)?).ok()?;
        let rel = raw.trim().strip_prefix("gitdir:")?.trim();
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        }
    };
    let head_bytes = read_bounded_bytes(&git_dir.join("HEAD"), 4096)?;
    let mut snapshot = head_bytes.clone();
    snapshot.push(b'\n');
    if let Ok(head_str) = std::str::from_utf8(&head_bytes)
        && let Some(ref_rel) = head_str.trim().strip_prefix("ref:").map(str::trim)
        && !ref_rel.starts_with('/')
        && !ref_rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        let common_dir = read_bounded_bytes(&git_dir.join("commondir"), 4096)
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| {
                let trimmed = s.trim();
                let p = Path::new(trimmed);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    git_dir.join(p)
                }
            })
            .unwrap_or_else(|| git_dir.clone());
        if let Some(oid) = read_bounded_bytes(&git_dir.join(ref_rel), 256)
            .or_else(|| read_bounded_bytes(&common_dir.join(ref_rel), 256))
        {
            snapshot.extend_from_slice(&oid);
        } else if let Ok(meta) = std::fs::metadata(common_dir.join("packed-refs")) {
            snapshot.extend_from_slice(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                snapshot.extend_from_slice(&dur.as_nanos().to_le_bytes());
            }
        }
    }
    Some(snapshot)
}

struct PluginManifest {
    name: Option<String>,
    skills_rel: Option<String>,
}

fn read_plugin_manifest_in_dir(dir: &Path) -> Option<PluginManifest> {
    for rel in [
        ".codex-plugin/plugin.json",
        ".trae-plugin/plugin.json",
        ".claude-plugin/plugin.json",
    ] {
        let manifest_path = dir.join(rel);
        let Some(bytes) = read_bounded_bytes(&manifest_path, PLUGIN_MANIFEST_LIMIT) else {
            continue;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let name = val["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| is_valid_command_name(s))
            .map(str::to_owned);
        let skills_rel = val["skills"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            .map(str::to_owned);
        return Some(PluginManifest { name, skills_rel });
    }
    None
}

fn find_ancestor_plugin_manifest(canon_skill_dir: &Path) -> Option<String> {
    for ancestor in canon_skill_dir.ancestors().take(8) {
        if matches!(
            ancestor.file_name().and_then(|s| s.to_str()),
            Some(".git" | ".codex" | ".agents" | ".trae" | ".traex" | ".claude")
        ) {
            break;
        }
        if let Some(manifest) = read_plugin_manifest_in_dir(ancestor)
            && let Some(name) = manifest.name
        {
            return Some(name);
        }
        if ancestor.join(".git").exists() {
            break;
        }
    }
    None
}

fn resolve_native_plugin_namespace(
    canon_dir: &Path,
    plugin_id: Option<&str>,
    scope: Option<&str>,
) -> std::result::Result<Option<String>, ()> {
    if let Some(pid) = plugin_id {
        let id_ns = pid
            .split('@')
            .next()
            .map(str::trim)
            .filter(|s| is_valid_command_name(s))
            .ok_or(())?;
        if let Some(manifest_ns) = find_ancestor_plugin_manifest(canon_dir)
            && manifest_ns != id_ns
        {
            return Err(());
        }
        return Ok(Some(id_ns.to_owned()));
    }
    if matches!(scope, Some("repo" | "system")) {
        return Ok(None);
    }
    Ok(find_ancestor_plugin_manifest(canon_dir))
}

pub(super) fn inspect_verified_native_path(
    agent: &str,
    project: &Path,
    environment: &AgentEnvironment,
    entry: &NativeSkillEntry,
    requested: &str,
    expected_stamp: Option<FileStamp>,
) -> Option<SkillInfo> {
    let skill_md = Path::new(&entry.path);
    if !is_valid_lookup_name(requested)
        || !skill_md.is_absolute()
        || skill_md.file_name().and_then(|s| s.to_str()) != Some("SKILL.md")
        || !is_native_path_enabled(
            agent,
            project,
            environment,
            skill_md,
            entry.plugin_id.as_deref(),
            requested,
        )
    {
        return None;
    }
    let dir = skill_md.parent()?;
    let canon_dir = dir.canonicalize().ok()?;
    let canon_slug = canon_dir.file_name()?.to_str()?;
    let plugin_ns = resolve_native_plugin_namespace(
        &canon_dir,
        entry.plugin_id.as_deref(),
        entry.scope.as_deref(),
    )
    .ok()?;
    let (info, raw_name) =
        super::claude_skills::inspect_with_raw_name_limit(&canon_dir, requested, SKILL_FILE_LIMIT)
            .ok()
            .flatten()?;
    let still_matches = match &raw_name {
        super::claude_skills::FrontmatterField::Scalar(_)
        | super::claude_skills::FrontmatterField::MissingOrNull => {
            effective_command_name(&raw_name, canon_slug).is_some_and(|base| match &plugin_ns {
                Some(ns) => format!("{ns}:{base}") == requested,
                None => base == requested,
            })
        }
        super::claude_skills::FrontmatterField::Invalid => {
            expected_stamp.is_some() && FileStamp::capture(skill_md) == expected_stamp
        }
    };
    still_matches.then_some(info)
}

fn infer_cached_plugin_id(canon_md: &Path, homes: &[PathBuf]) -> Option<(PathBuf, String)> {
    for home_dir in homes {
        let Ok(canon_cache) = home_dir.join("plugins/cache").canonicalize() else {
            continue;
        };
        let Ok(rel) = canon_md.strip_prefix(&canon_cache) else {
            continue;
        };
        let mut comps = rel.components();
        let (
            Some(std::path::Component::Normal(mp_os)),
            Some(std::path::Component::Normal(plugin_os)),
        ) = (comps.next(), comps.next())
        else {
            continue;
        };
        let (Some(mp_name), Some(plugin_name)) = (mp_os.to_str(), plugin_os.to_str()) else {
            continue;
        };
        if safe_plugin_component(mp_name) && safe_plugin_component(plugin_name) {
            return Some((home_dir.clone(), format!("{plugin_name}@{mp_name}")));
        }
    }
    None
}

fn is_traex_installed_by_default(
    traex_home: &Path,
    plugin_id: &str,
    marketplaces: &HashMap<String, Option<PathBuf>>,
) -> bool {
    let Some((plugin_ns, mp_name)) = plugin_id.split_once('@') else {
        return false;
    };
    if !safe_plugin_component(plugin_ns) || !safe_plugin_component(mp_name) {
        return false;
    }
    let mut manifest_paths = Vec::with_capacity(2);
    if let Some(Some(src_dir)) = marketplaces.get(mp_name) {
        manifest_paths.push(src_dir.join(".agents/plugins/marketplace.json"));
    }
    manifest_paths.push(
        traex_home
            .join(".tmp/marketplaces")
            .join(mp_name)
            .join(".agents/plugins/marketplace.json"),
    );
    for manifest_path in manifest_paths {
        let Some(bytes) = read_bounded_bytes(&manifest_path, CONFIG_FILE_LIMIT as usize) else {
            continue;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(entries) = val["plugins"].as_array() else {
            continue;
        };
        for item in entries.iter().take(DIR_ENTRY_LIMIT) {
            if item["name"].as_str() == Some(plugin_ns) {
                return item["policy"]["installation"].as_str() == Some("INSTALLED_BY_DEFAULT");
            }
        }
    }
    false
}

pub(super) fn is_traex_plugin_enabled_in_dir(
    traex_home: &Path,
    plugin_id: &str,
    state: &ConfigState,
) -> bool {
    if let Some(&enabled) = state.plugins.get(plugin_id) {
        return enabled;
    }
    if !state.has_plugin_or_marketplace_config {
        return true;
    }
    is_traex_installed_by_default(traex_home, plugin_id, &state.marketplaces)
}

pub(crate) fn traex_home_dirs(environment: &AgentEnvironment, home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(th) = crate::agent_environment::configured_variable("TRAE_HOME", environment)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            crate::agent_environment::configured_variable("TRAEX_HOME", environment)
                .filter(|v| !v.is_empty())
        })
    {
        vec![PathBuf::from(th)]
    } else if let Some(h) = home {
        vec![h.join(".trae"), h.join(".traex")]
    } else {
        Vec::new()
    }
}

pub(super) fn is_native_path_enabled(
    agent: &str,
    project: &Path,
    environment: &AgentEnvironment,
    skill_md: &Path,
    plugin_id: Option<&str>,
    command_name: &str,
) -> bool {
    let Ok(canon_md) = skill_md.canonicalize() else {
        return false;
    };
    let state = load_effective_config_state(agent, project, environment);
    let home = crate::agent_environment::configured_variable("HOME", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if agent == "codex" {
        let codex_homes: Vec<PathBuf> =
            crate::agent_environment::configured_variable("CODEX_HOME", environment)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| h.join(".codex")))
                .into_iter()
                .collect();
        if let Some((_, inferred_pid)) = infer_cached_plugin_id(&canon_md, &codex_homes) {
            let pid = plugin_id.unwrap_or(inferred_pid.as_str());
            if state.plugins.get(pid) != Some(&true) {
                return false;
            }
        } else if let Some(pid) = plugin_id
            && state.plugins.get(pid) == Some(&false)
        {
            return false;
        }
    } else if agent == "traex" {
        let traex_dirs = traex_home_dirs(environment, home.as_deref());
        if let Some((traex_dir, inferred_pid)) = infer_cached_plugin_id(&canon_md, &traex_dirs) {
            let pid = plugin_id.unwrap_or(inferred_pid.as_str());
            if !is_traex_plugin_enabled_in_dir(&traex_dir, pid, &state) {
                return false;
            }
        } else if let Some(pid) = plugin_id
            && state.plugins.get(pid) == Some(&false)
        {
            return false;
        }
    }
    is_skill_enabled(&state.rules, &canon_md, command_name)
}

fn inspect_candidate(
    dir_path: &Path,
    requested: &str,
    fallback_display_name: &str,
    seen_skill_md: &mut HashSet<PathBuf>,
) -> Result<Option<Candidate>> {
    let canon_dir = match dir_path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let Some(canon_slug) = canon_dir.file_name().and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    let Some((info, raw_name)) = super::claude_skills::inspect_with_raw_name_limit(
        &canon_dir,
        fallback_display_name,
        SKILL_FILE_LIMIT,
    )?
    else {
        return Ok(None);
    };
    let Some(command_name) = effective_command_name(&raw_name, canon_slug) else {
        return Ok(None);
    };
    if command_name != requested {
        return Ok(None);
    }
    let Ok(skill_md) = canon_dir.join("SKILL.md").canonicalize() else {
        return Ok(None);
    };
    if !seen_skill_md.insert(skill_md.clone()) {
        return Ok(None);
    }
    Ok(Some(Candidate {
        skill_md,
        command_name: command_name.to_owned(),
        info,
    }))
}

#[derive(Debug)]
struct Candidate {
    skill_md: PathBuf,
    command_name: String,
    info: SkillInfo,
}

fn safe_plugin_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && !s.starts_with('.')
        && !s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

fn cached_version_sort_key(name: &str) -> (u8, u64, u64, u64, bool, &str) {
    if name == "local" {
        return (2, 0, 0, 0, true, name);
    }
    let trimmed = name
        .strip_prefix('v')
        .or_else(|| name.strip_prefix('V'))
        .unwrap_or(name);
    let (core, suffix) = match trimmed.find(['-', '+']) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    let mut parts = core.split('.');
    if let (Some(maj_s), Some(min_s), Some(pat_s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
        && let (Ok(maj), Ok(min), Ok(pat)) = (
            maj_s.parse::<u64>(),
            min_s.parse::<u64>(),
            pat_s.parse::<u64>(),
        )
    {
        let is_stable = !suffix.starts_with('-');
        return (1, maj, min, pat, is_stable, name);
    }
    (0, 0, 0, 0, false, name)
}

fn select_cached_plugin_version(plugin_dir: &Path, check_active_file: bool) -> Option<PathBuf> {
    if check_active_file
        && let Some(bytes) = read_bounded_bytes(&plugin_dir.join(".active-version"), 256)
        && let Ok(raw) = String::from_utf8(bytes)
    {
        let active = raw.trim();
        if safe_plugin_component(active) {
            let candidate = plugin_dir.join(active);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    let listing = std::fs::read_dir(plugin_dir).ok()?;
    let mut best_name: Option<String> = None;
    for entry in listing.take(DIR_SCAN_CEILING).filter_map(Result::ok) {
        let Some(entry_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !safe_plugin_component(&entry_name) || !entry.path().is_dir() {
            continue;
        }
        let replace = match &best_name {
            None => true,
            Some(cur) => cached_version_sort_key(&entry_name) > cached_version_sort_key(cur),
        };
        if replace {
            best_name = Some(entry_name);
        }
    }
    best_name.map(|ver| plugin_dir.join(ver))
}

fn collect_plugin_root_candidates(
    version_dir: &Path,
    plugin_ns: &str,
    skill_part: &str,
    full_requested: &str,
    seen_skill_md: &mut HashSet<PathBuf>,
) -> Result<Vec<Candidate>> {
    let canon_root = match version_dir.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let manifest = read_plugin_manifest_in_dir(&canon_root);
    if let Some(m) = &manifest
        && let Some(manifest_name) = &m.name
        && manifest_name != plugin_ns
    {
        return Ok(Vec::new());
    }
    let skills_dir = match manifest.and_then(|m| m.skills_rel) {
        Some(rel) => {
            let trimmed = rel.trim_start_matches("./").trim_end_matches('/');
            let joined = if trimmed.is_empty() || trimmed == "." {
                canon_root.clone()
            } else {
                canon_root.join(trimmed)
            };
            let Ok(canon_skills) = joined.canonicalize() else {
                return Ok(Vec::new());
            };
            if !canon_skills.starts_with(&canon_root) {
                return Ok(Vec::new());
            }
            canon_skills
        }
        None => canon_root.join("skills"),
    };
    let mut found = Vec::new();
    if skills_dir == canon_root
        && let Some(mut root_cand) =
            inspect_candidate(&canon_root, skill_part, full_requested, seen_skill_md)?
    {
        root_cand.command_name = full_requested.to_owned();
        found.push(root_cand);
    }
    for mut cand in collect_scope_candidates_with_fallback(
        &[(skills_dir, false)],
        skill_part,
        full_requested,
        seen_skill_md,
    )? {
        cand.command_name = full_requested.to_owned();
        found.push(cand);
    }
    Ok(found)
}

fn collect_codex_plugin_candidates(
    codex_home: &Path,
    requested: &str,
    plugins: &HashMap<String, bool>,
) -> Result<Vec<Candidate>> {
    let Some((plugin_ns, skill_part)) = requested.split_once(':') else {
        return Ok(Vec::new());
    };
    if !is_valid_command_name(plugin_ns) || !is_valid_command_name(skill_part) {
        return Ok(Vec::new());
    }
    let mut plugin_ids: Vec<&str> = plugins
        .iter()
        .filter_map(|(id, enabled)| (*enabled).then_some(id.as_str()))
        .collect();
    plugin_ids.sort_unstable();
    plugin_ids.truncate(DIR_ENTRY_LIMIT);

    let cache_base = codex_home.join("plugins/cache");
    let mut seen_skill_md = HashSet::new();
    let mut out = Vec::new();
    for plugin_id in plugin_ids {
        let Some((id_plugin, marketplace)) = plugin_id.split_once('@') else {
            continue;
        };
        if id_plugin != plugin_ns
            || !safe_plugin_component(id_plugin)
            || !safe_plugin_component(marketplace)
        {
            continue;
        }
        let plugin_cache_dir = cache_base.join(marketplace).join(id_plugin);
        let Some(version_dir) = select_cached_plugin_version(&plugin_cache_dir, false) else {
            continue;
        };
        out.extend(collect_plugin_root_candidates(
            &version_dir,
            plugin_ns,
            skill_part,
            requested,
            &mut seen_skill_md,
        )?);
    }
    Ok(out)
}

pub(crate) fn find_traex_plugin_in_home(
    traex_home: &Path,
    requested: &str,
    state: &ConfigState,
) -> Result<Option<SkillInfo>> {
    let Some((plugin_ns, skill_part)) = requested.split_once(':') else {
        return Ok(None);
    };
    if !safe_plugin_component(plugin_ns) || !is_valid_command_name(skill_part) {
        return Ok(None);
    }
    let cache_base = traex_home.join("plugins/cache");
    let Ok(listing) = std::fs::read_dir(&cache_base) else {
        return Ok(None);
    };
    let mut marketplaces: Vec<_> = listing
        .take(DIR_SCAN_CEILING)
        .filter_map(Result::ok)
        .collect();
    marketplaces.sort_by_key(std::fs::DirEntry::file_name);
    marketplaces.truncate(64);

    let mut seen_skill_md = HashSet::new();
    let mut candidates = Vec::new();
    for mp_entry in marketplaces {
        let Some(mp_name) = mp_entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !safe_plugin_component(&mp_name) || !mp_entry.path().is_dir() {
            continue;
        }
        let plugin_id = format!("{plugin_ns}@{mp_name}");
        if !is_traex_plugin_enabled_in_dir(traex_home, &plugin_id, state) {
            continue;
        }
        let plugin_cache_dir = mp_entry.path().join(plugin_ns);
        let Some(version_dir) = select_cached_plugin_version(&plugin_cache_dir, true) else {
            continue;
        };
        candidates.extend(collect_plugin_root_candidates(
            &version_dir,
            plugin_ns,
            skill_part,
            requested,
            &mut seen_skill_md,
        )?);
    }
    candidates.sort_by(|a, b| a.skill_md.cmp(&b.skill_md));
    for candidate in candidates {
        if is_skill_enabled(&state.rules, &candidate.skill_md, &candidate.command_name) {
            return Ok(Some(candidate.info));
        }
    }
    Ok(None)
}

pub(crate) fn find(
    project: &Path,
    name: &str,
    environment: &AgentEnvironment,
) -> Result<Option<SkillInfo>> {
    if !is_valid_lookup_name(name) {
        bail!("Skill 名称无效");
    }
    let home = crate::agent_environment::configured_variable("HOME", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_home = crate::agent_environment::configured_variable("CODEX_HOME", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".codex")));

    let state = load_effective_config_state("codex", project, environment);

    let mut repo_roots = Vec::new();
    for parent in project.ancestors().take(32) {
        repo_roots.push((parent.join(".agents/skills"), false));
        repo_roots.push((parent.join(".codex/skills"), false));
        if parent.join(".git").exists() {
            break;
        }
    }
    if let Some(info) = find_enabled_in_roots(&repo_roots, name, &state.rules)? {
        return Ok(Some(info));
    }

    let mut user_roots = Vec::new();
    if let Some(codex_home) = &codex_home {
        user_roots.push((codex_home.join("skills"), true));
    }
    if let Some(home) = &home {
        user_roots.push((home.join(".agents/skills"), false));
    }
    let mut user_candidates = collect_scope_candidates(&user_roots, name)?;
    if let Some(codex_home) = &codex_home {
        user_candidates.extend(collect_codex_plugin_candidates(
            codex_home,
            name,
            &state.plugins,
        )?);
    }
    user_candidates.sort_by(|a, b| a.skill_md.cmp(&b.skill_md));
    for candidate in user_candidates {
        if is_skill_enabled(&state.rules, &candidate.skill_md, &candidate.command_name) {
            return Ok(Some(candidate.info));
        }
    }

    let mut system_roots = Vec::new();
    if let Some(codex_home) = &codex_home {
        system_roots.push((codex_home.join("skills/.system"), false));
    }
    if let Some(info) = find_enabled_in_roots(&system_roots, name, &state.rules)? {
        return Ok(Some(info));
    }
    Ok(None)
}

pub(super) fn find_enabled_in_roots(
    scope_roots: &[(PathBuf, bool)],
    name: &str,
    rules: &[SkillConfigRule],
) -> Result<Option<SkillInfo>> {
    let mut candidates = collect_scope_candidates(scope_roots, name)?;
    candidates.sort_by(|a, b| a.skill_md.cmp(&b.skill_md));
    for candidate in candidates {
        if is_skill_enabled(rules, &candidate.skill_md, &candidate.command_name) {
            return Ok(Some(candidate.info));
        }
    }
    Ok(None)
}

#[derive(Default)]
pub(crate) struct ConfigState {
    pub(crate) rules: Vec<SkillConfigRule>,
    pub(crate) plugins: HashMap<String, bool>,
    pub(crate) marketplaces: HashMap<String, Option<PathBuf>>,
    pub(crate) has_plugin_or_marketplace_config: bool,
}

fn expand_home_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    Some(if raw == "~" {
        home.map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(raw))
    } else {
        PathBuf::from(raw)
    })
}

fn read_toml_file(path: &Path) -> Option<String> {
    let canonical = path.canonicalize().ok()?;
    let file = std::fs::File::open(&canonical).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > CONFIG_FILE_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    if file
        .take(CONFIG_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > CONFIG_FILE_LIMIT
    {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn git_repo_trust_roots(git_root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![git_root.to_path_buf()];
    if let Ok(canon) = git_root.canonicalize()
        && canon != git_root
    {
        roots.push(canon);
    }
    let dot_git = git_root.join(".git");
    if dot_git.is_file()
        && let Some(raw) =
            read_bounded_bytes(&dot_git, 4096).and_then(|b| String::from_utf8(b).ok())
        && let Some(rel) = raw.trim().strip_prefix("gitdir:").map(str::trim)
    {
        let p = Path::new(rel);
        let git_dir = if p.is_absolute() {
            p.to_path_buf()
        } else {
            git_root.join(p)
        };
        let common_dir = read_bounded_bytes(&git_dir.join("commondir"), 4096)
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| {
                let trimmed = s.trim();
                let cp = Path::new(trimmed);
                if cp.is_absolute() {
                    cp.to_path_buf()
                } else {
                    git_dir.join(cp)
                }
            })
            .unwrap_or(git_dir);
        let resolved_common = common_dir.canonicalize().unwrap_or(common_dir);
        if resolved_common.file_name().and_then(|s| s.to_str()) == Some(".git")
            && let Some(main_repo) = resolved_common.parent()
        {
            roots.push(main_repo.to_path_buf());
            if let Ok(canon_main) = main_repo.canonicalize()
                && canon_main != main_repo
            {
                roots.push(canon_main);
            }
        }
    }
    roots
}

fn lookup_project_trust(project_trust: &HashMap<PathBuf, bool>, dir: &Path) -> Option<bool> {
    if let Ok(canon) = dir.canonicalize()
        && let Some(&trusted) = project_trust.get(&canon)
    {
        return Some(trusted);
    }
    project_trust.get(dir).copied()
}

fn merge_plugins_and_marketplaces(
    state: &mut ConfigState,
    layer: ParsedConfigLayer,
    home: Option<&Path>,
) {
    if layer.saw_plugins_section || !layer.plugins.is_empty() || !layer.marketplaces.is_empty() {
        state.has_plugin_or_marketplace_config = true;
    }
    for (plugin_id, explicit_enabled) in layer.plugins {
        if state.plugins.len() < DIR_ENTRY_LIMIT || state.plugins.contains_key(&plugin_id) {
            match explicit_enabled {
                Some(enabled) => {
                    state.plugins.insert(plugin_id, enabled);
                }
                None => {
                    state.plugins.entry(plugin_id).or_insert(true);
                }
            }
        }
    }
    for (mp_name, raw_source) in layer.marketplaces {
        if state.marketplaces.len() < DIR_ENTRY_LIMIT || state.marketplaces.contains_key(&mp_name) {
            let source_path = raw_source.and_then(|s| normalize_rule_path(&s, home));
            match state.marketplaces.get_mut(&mp_name) {
                Some(existing) => {
                    if source_path.is_some() {
                        *existing = source_path;
                    }
                }
                None => {
                    state.marketplaces.insert(mp_name, source_path);
                }
            }
        }
    }
}

pub(crate) fn load_effective_config_state(
    agent: &str,
    project: &Path,
    environment: &AgentEnvironment,
) -> ConfigState {
    let home = crate::agent_environment::configured_variable("HOME", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_home = crate::agent_environment::configured_variable("CODEX_HOME", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            if agent == "codex" {
                home.as_ref().map(|h| h.join(".codex"))
            } else {
                None
            }
        });

    let mut state = ConfigState::default();
    let mut base_files = Vec::new();
    let mut legacy_rule_files = Vec::new();
    if agent == "codex" {
        base_files.push(PathBuf::from("/etc/codex/config.toml"));
        if let Some(codex_home) = &codex_home {
            base_files.push(codex_home.join("config.toml"));
        }
    } else if agent == "traex" {
        base_files.push(PathBuf::from("/etc/trae/traecli.toml"));
        if let Some(codex_home) = &codex_home {
            legacy_rule_files.push(codex_home.join("config.toml"));
        }
        if let Some(th) = crate::agent_environment::configured_variable("TRAE_HOME", environment)
            .filter(|v| !v.is_empty())
            .or_else(|| {
                crate::agent_environment::configured_variable("TRAEX_HOME", environment)
                    .filter(|v| !v.is_empty())
            })
            .map(PathBuf::from)
        {
            let primary = th.join("traecli.toml");
            if !primary.is_file() {
                legacy_rule_files.push(th.join("config.toml"));
            }
            base_files.push(primary);
        } else if let Some(home) = &home {
            let dot_trae = home.join(".trae");
            let primary = dot_trae.join("traecli.toml");
            if primary.is_file() || dot_trae.is_dir() {
                if !primary.is_file() {
                    legacy_rule_files.push(dot_trae.join("config.toml"));
                }
                base_files.push(primary);
            } else {
                let fallback = home.join(".traex/traecli.toml");
                if !fallback.is_file() {
                    legacy_rule_files.push(home.join(".traex/config.toml"));
                }
                base_files.push(fallback);
            }
        }
    }

    for path in &legacy_rule_files {
        if let Some(text) = read_toml_file(path) {
            state
                .rules
                .extend(parse_codex_config_toml(&text, home.as_deref()).rules);
        }
    }

    let mut project_trust: HashMap<PathBuf, bool> = HashMap::new();
    for path in &base_files {
        let Some(text) = read_toml_file(path) else {
            continue;
        };
        let mut layer = parse_codex_config_toml(&text, home.as_deref());
        state.rules.extend(std::mem::take(&mut layer.rules));
        for (raw_proj, is_trusted) in std::mem::take(&mut layer.projects) {
            let Some(expanded) = expand_home_path(&raw_proj, home.as_deref()) else {
                continue;
            };
            if project_trust.len() < DIR_ENTRY_LIMIT * 2 || project_trust.contains_key(&expanded) {
                if let Ok(canon) = expanded.canonicalize() {
                    project_trust.insert(canon, is_trusted);
                }
                project_trust.insert(expanded, is_trusted);
            }
        }
        merge_plugins_and_marketplaces(&mut state, layer, home.as_deref());
    }

    let mut chain = Vec::new();
    let mut found_git_root = None;
    for ancestor in project.ancestors().take(32) {
        chain.push(ancestor.to_path_buf());
        if ancestor.join(".git").exists() {
            found_git_root = Some(ancestor.to_path_buf());
            break;
        }
    }
    if found_git_root.is_none() {
        chain.truncate(1);
    }
    chain.reverse();

    let repo_is_trusted = found_git_root.as_deref().is_some_and(|git_root| {
        git_repo_trust_roots(git_root)
            .iter()
            .any(|root| project_trust.get(root) == Some(&true))
    });

    for dir in chain {
        let dir_trusted = match lookup_project_trust(&project_trust, &dir) {
            Some(explicit) => explicit,
            None => repo_is_trusted,
        };
        if !dir_trusted {
            continue;
        }
        let proj_files: Vec<PathBuf> = if agent == "codex" {
            vec![dir.join(".codex/config.toml")]
        } else if agent == "traex" {
            let dot_trae = dir.join(".trae");
            if dot_trae.is_dir() {
                vec![dot_trae.join("traecli.toml")]
            } else {
                vec![dir.join(".traex/traecli.toml")]
            }
        } else {
            Vec::new()
        };
        for path in proj_files {
            let Some(text) = read_toml_file(&path) else {
                continue;
            };
            let layer = parse_codex_config_toml(&text, home.as_deref());
            // Project layers override `[plugins]` / `[marketplaces]` when trusted,
            // but never grant self-trust or alter global `[[skills.config]]` rules.
            merge_plugins_and_marketplaces(&mut state, layer, home.as_deref());
        }
    }

    state
}

fn collect_scope_candidates(roots: &[(PathBuf, bool)], requested: &str) -> Result<Vec<Candidate>> {
    let mut seen_skill_md = HashSet::new();
    collect_scope_candidates_with_fallback(roots, requested, requested, &mut seen_skill_md)
}

fn collect_scope_candidates_with_fallback(
    roots: &[(PathBuf, bool)],
    requested: &str,
    fallback_display_name: &str,
    seen_skill_md: &mut HashSet<PathBuf>,
) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();

    for (root, skip_system) in roots {
        if !(*skip_system && requested == ".system")
            && let Some(candidate) = inspect_candidate(
                &root.join(requested),
                requested,
                fallback_display_name,
                seen_skill_md,
            )?
        {
            out.push(candidate);
        }

        let mut visited_dirs = HashSet::new();
        if let Ok(canon_root) = root.canonicalize() {
            visited_dirs.insert(canon_root);
        }
        let mut queue = VecDeque::from([(root.clone(), 0_usize)]);
        let mut walked = 0_usize;
        while let Some((dir, depth)) = queue.pop_front() {
            if walked >= WALK_DIR_LIMIT {
                break;
            }
            walked += 1;
            let Ok(listing) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = listing
                .take(DIR_SCAN_CEILING)
                .filter_map(Result::ok)
                .collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);
            entries.truncate(DIR_ENTRY_LIMIT);
            for entry in entries {
                let Some(entry_name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if entry_name.starts_with('.')
                    || matches!(entry_name.as_str(), "node_modules" | "target")
                {
                    continue;
                }
                let entry_path = entry.path();
                if let Ok(Some(candidate)) =
                    inspect_candidate(&entry_path, requested, fallback_display_name, seen_skill_md)
                {
                    out.push(candidate);
                }
                if depth + 1 < WALK_DEPTH_LIMIT
                    && std::fs::metadata(&entry_path).is_ok_and(|meta| meta.is_dir())
                    && let Ok(canon_dir) = entry_path.canonicalize()
                    && visited_dirs.insert(canon_dir)
                {
                    queue.push_back((entry_path, depth + 1));
                }
            }
        }
    }
    Ok(out)
}

fn normalize_rule_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let expanded = if raw == "~" {
        home.map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw))
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(raw))
    } else {
        PathBuf::from(raw)
    };
    Some(std::fs::canonicalize(&expanded).unwrap_or(expanded))
}

#[derive(Default)]
struct RawRule {
    path: Option<String>,
    name: Option<String>,
    enabled: Option<bool>,
}

impl RawRule {
    fn finish(self, home: Option<&Path>) -> Option<SkillConfigRule> {
        let enabled = self.enabled?;
        let path = self
            .path
            .as_deref()
            .and_then(|p| normalize_rule_path(p, home));
        let name = self.name.filter(|n| !n.is_empty());
        if path.is_none() && name.is_none() {
            return None;
        }
        Some(SkillConfigRule {
            path,
            name,
            enabled,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Equals,
    Comma,
    Dot,
    Newline,
    Str(String),
    Bare(String),
}

enum TomlVal {
    Str(String),
    Bool(bool),
    Array(Vec<TomlVal>),
    Table(Vec<(Vec<String>, TomlVal)>),
    Other,
}

fn tokenize_toml(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input.trim_start_matches('\u{feff}').chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < chars.len() {
        match chars[i] {
            ' ' | '\t' | '\r' => i += 1,
            '\n' => {
                tokens.push(Token::Newline);
                i += 1;
            }
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            '{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            '}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            '=' => {
                tokens.push(Token::Equals);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            '.' => {
                tokens.push(Token::Dot);
                i += 1;
            }
            '"' => {
                if i + 2 < chars.len() && chars[i + 1] == '"' && chars[i + 2] == '"' {
                    i += 3;
                    if i < chars.len() && chars[i] == '\r' {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '\n' {
                        i += 1;
                    }
                    let mut s = String::new();
                    while i < chars.len() {
                        if i + 2 < chars.len()
                            && chars[i] == '"'
                            && chars[i + 1] == '"'
                            && chars[i + 2] == '"'
                        {
                            i += 3;
                            break;
                        }
                        if chars[i] == '\\' {
                            i += 1;
                            if let Some(ch) = consume_basic_escape(&chars, &mut i, true) {
                                s.push(ch);
                            }
                        } else {
                            s.push(chars[i]);
                            i += 1;
                        }
                    }
                    tokens.push(Token::Str(s));
                } else {
                    i += 1;
                    let mut s = String::new();
                    while i < chars.len() && chars[i] != '"' && chars[i] != '\n' {
                        if chars[i] == '\\' {
                            i += 1;
                            if let Some(ch) = consume_basic_escape(&chars, &mut i, false) {
                                s.push(ch);
                            }
                        } else {
                            s.push(chars[i]);
                            i += 1;
                        }
                    }
                    if i < chars.len() && chars[i] == '"' {
                        i += 1;
                    }
                    tokens.push(Token::Str(s));
                }
            }
            '\'' => {
                if i + 2 < chars.len() && chars[i + 1] == '\'' && chars[i + 2] == '\'' {
                    i += 3;
                    if i < chars.len() && chars[i] == '\r' {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '\n' {
                        i += 1;
                    }
                    let mut s = String::new();
                    while i < chars.len() {
                        if i + 2 < chars.len()
                            && chars[i] == '\''
                            && chars[i + 1] == '\''
                            && chars[i + 2] == '\''
                        {
                            i += 3;
                            break;
                        }
                        s.push(chars[i]);
                        i += 1;
                    }
                    tokens.push(Token::Str(s));
                } else {
                    i += 1;
                    let mut s = String::new();
                    while i < chars.len() && chars[i] != '\'' && chars[i] != '\n' {
                        s.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '\'' {
                        i += 1;
                    }
                    tokens.push(Token::Str(s));
                }
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !matches!(
                        chars[i],
                        ' ' | '\t'
                            | '\r'
                            | '\n'
                            | '#'
                            | '['
                            | ']'
                            | '{'
                            | '}'
                            | '='
                            | ','
                            | '.'
                            | '"'
                            | '\''
                    )
                {
                    i += 1;
                }
                let bare: String = chars[start..i].iter().collect();
                tokens.push(Token::Bare(bare));
            }
        }
    }
    tokens
}

fn consume_basic_escape(chars: &[char], i: &mut usize, multiline: bool) -> Option<char> {
    if *i >= chars.len() {
        return None;
    }
    let ch = chars[*i];
    *i += 1;
    match ch {
        '"' => Some('"'),
        '\\' => Some('\\'),
        'b' => Some('\u{0008}'),
        'f' => Some('\u{000C}'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'u' => consume_hex_unicode(chars, i, 4),
        'U' => consume_hex_unicode(chars, i, 8),
        ' ' | '\t' | '\r' | '\n' if multiline => {
            while *i < chars.len() && matches!(chars[*i], ' ' | '\t' | '\r' | '\n') {
                *i += 1;
            }
            None
        }
        other => Some(other),
    }
}

fn consume_hex_unicode(chars: &[char], i: &mut usize, digits: usize) -> Option<char> {
    if *i + digits > chars.len() {
        return None;
    }
    let hex: String = chars[*i..*i + digits].iter().collect();
    *i += digits;
    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
}

fn parse_key_segments(tokens: &[Token], pos: &mut usize) -> Option<Vec<String>> {
    let mut segs = Vec::new();
    loop {
        match tokens.get(*pos) {
            Some(Token::Bare(s) | Token::Str(s)) => {
                segs.push(s.clone());
                *pos += 1;
            }
            _ => return None,
        }
        if tokens.get(*pos) == Some(&Token::Dot) {
            *pos += 1;
        } else {
            break;
        }
    }
    Some(segs)
}

fn skip_newlines(tokens: &[Token], pos: &mut usize) {
    while tokens.get(*pos) == Some(&Token::Newline) {
        *pos += 1;
    }
}

fn parse_value(tokens: &[Token], pos: &mut usize, depth: usize) -> TomlVal {
    if depth > 16 {
        return TomlVal::Other;
    }
    match tokens.get(*pos) {
        Some(Token::Str(s)) => {
            let v = s.clone();
            *pos += 1;
            TomlVal::Str(v)
        }
        Some(Token::Bare(b)) if b == "true" || b == "false" => {
            let v = b == "true";
            *pos += 1;
            TomlVal::Bool(v)
        }
        Some(Token::LBracket) => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_newlines(tokens, pos);
                if *pos >= tokens.len() || tokens[*pos] == Token::RBracket {
                    if tokens.get(*pos) == Some(&Token::RBracket) {
                        *pos += 1;
                    }
                    break;
                }
                items.push(parse_value(tokens, pos, depth + 1));
                skip_newlines(tokens, pos);
                if tokens.get(*pos) == Some(&Token::Comma) {
                    *pos += 1;
                } else {
                    skip_newlines(tokens, pos);
                    if tokens.get(*pos) == Some(&Token::RBracket) {
                        *pos += 1;
                    }
                    break;
                }
            }
            TomlVal::Array(items)
        }
        Some(Token::LBrace) => {
            *pos += 1;
            let mut entries = Vec::new();
            loop {
                skip_newlines(tokens, pos);
                if *pos >= tokens.len() || tokens[*pos] == Token::RBrace {
                    if tokens.get(*pos) == Some(&Token::RBrace) {
                        *pos += 1;
                    }
                    break;
                }
                let Some(key) = parse_key_segments(tokens, pos) else {
                    while *pos < tokens.len() && tokens[*pos] != Token::RBrace {
                        *pos += 1;
                    }
                    if tokens.get(*pos) == Some(&Token::RBrace) {
                        *pos += 1;
                    }
                    break;
                };
                if tokens.get(*pos) == Some(&Token::Equals) {
                    *pos += 1;
                    let val = parse_value(tokens, pos, depth + 1);
                    entries.push((key, val));
                }
                skip_newlines(tokens, pos);
                if tokens.get(*pos) == Some(&Token::Comma) {
                    *pos += 1;
                } else {
                    skip_newlines(tokens, pos);
                    if tokens.get(*pos) == Some(&Token::RBrace) {
                        *pos += 1;
                    }
                    break;
                }
            }
            TomlVal::Table(entries)
        }
        Some(_) => {
            while *pos < tokens.len()
                && !matches!(
                    tokens[*pos],
                    Token::Newline | Token::Comma | Token::RBracket | Token::RBrace
                )
            {
                *pos += 1;
            }
            TomlVal::Other
        }
        None => TomlVal::Other,
    }
}

fn extract_inline_rules(val: TomlVal, home: Option<&Path>, rules: &mut Vec<SkillConfigRule>) {
    let TomlVal::Array(items) = val else {
        return;
    };
    for item in items {
        let TomlVal::Table(entries) = item else {
            continue;
        };
        let mut raw = RawRule::default();
        for (key, v) in entries {
            match (key.as_slice(), v) {
                ([k], TomlVal::Str(s)) if k == "path" => raw.path = Some(s),
                ([k], TomlVal::Str(s)) if k == "name" => raw.name = Some(s),
                ([k], TomlVal::Bool(b)) if k == "enabled" => raw.enabled = Some(b),
                _ => {}
            }
        }
        if let Some(rule) = raw.finish(home) {
            rules.push(rule);
        }
    }
}

#[derive(Default)]
struct ParsedConfigLayer {
    rules: Vec<SkillConfigRule>,
    plugins: Vec<(String, Option<bool>)>,
    saw_plugins_section: bool,
    projects: Vec<(String, bool)>,
    marketplaces: Vec<(String, Option<String>)>,
}

fn extract_inline_plugins(val: TomlVal, plugins: &mut Vec<(String, Option<bool>)>) {
    let TomlVal::Table(entries) = val else {
        return;
    };
    for (key, v) in entries {
        match (key.as_slice(), v) {
            ([plugin_id, field], TomlVal::Bool(enabled)) if field == "enabled" => {
                plugins.push((plugin_id.clone(), Some(enabled)));
            }
            ([plugin_id], TomlVal::Table(sub_entries)) => {
                plugins.push((plugin_id.clone(), None));
                for (sub_k, sub_v) in sub_entries {
                    if let ([field], TomlVal::Bool(enabled)) = (sub_k.as_slice(), sub_v)
                        && field == "enabled"
                    {
                        plugins.push((plugin_id.clone(), Some(enabled)));
                    }
                }
            }
            ([plugin_id, _, ..], _) => {
                plugins.push((plugin_id.clone(), None));
            }
            _ => {}
        }
    }
}

fn extract_inline_projects(val: TomlVal, projects: &mut Vec<(String, bool)>) {
    let TomlVal::Table(entries) = val else {
        return;
    };
    for (key, v) in entries {
        match (key.as_slice(), v) {
            ([proj_path, field], TomlVal::Str(level)) if field == "trust_level" => {
                projects.push((proj_path.clone(), level == "trusted"));
            }
            ([proj_path], TomlVal::Table(sub_entries)) => {
                for (sub_k, sub_v) in sub_entries {
                    if let ([field], TomlVal::Str(level)) = (sub_k.as_slice(), sub_v)
                        && field == "trust_level"
                    {
                        projects.push((proj_path.clone(), level == "trusted"));
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_inline_marketplaces(val: TomlVal, marketplaces: &mut Vec<(String, Option<String>)>) {
    let TomlVal::Table(entries) = val else {
        return;
    };
    for (key, v) in entries {
        match (key.as_slice(), v) {
            ([mp_name, field], TomlVal::Str(source)) if field == "source" => {
                marketplaces.push((mp_name.clone(), Some(source)));
            }
            ([mp_name], TomlVal::Table(sub_entries)) => {
                let mut found_src = None;
                for (sub_k, sub_v) in sub_entries {
                    if let ([field], TomlVal::Str(source)) = (sub_k.as_slice(), sub_v)
                        && field == "source"
                    {
                        found_src = Some(source);
                    }
                }
                marketplaces.push((mp_name.clone(), found_src));
            }
            _ => {}
        }
    }
}

fn parse_codex_config_toml(input: &str, home: Option<&Path>) -> ParsedConfigLayer {
    let tokens = tokenize_toml(input);
    let mut pos = 0;
    let mut current_table: Vec<String> = Vec::new();
    let mut active_rule: Option<RawRule> = None;
    let mut out = ParsedConfigLayer::default();

    while pos < tokens.len() {
        skip_newlines(&tokens, &mut pos);
        if pos >= tokens.len() {
            break;
        }
        if tokens[pos] == Token::LBracket {
            let is_array = tokens.get(pos + 1) == Some(&Token::LBracket);
            pos += if is_array { 2 } else { 1 };
            let header = parse_key_segments(&tokens, &mut pos);
            if is_array {
                if tokens.get(pos) == Some(&Token::RBracket) {
                    pos += 1;
                }
                if tokens.get(pos) == Some(&Token::RBracket) {
                    pos += 1;
                }
            } else if tokens.get(pos) == Some(&Token::RBracket) {
                pos += 1;
            }
            if let Some(segs) = header {
                let is_subtable_of_active = active_rule.is_some()
                    && segs.len() > 2
                    && segs[0] == "skills"
                    && segs[1] == "config";
                if !is_subtable_of_active
                    && let Some(prev) = active_rule.take()
                    && let Some(rule) = prev.finish(home)
                {
                    out.rules.push(rule);
                }
                if is_array && segs.as_slice() == ["skills", "config"] {
                    active_rule = Some(RawRule::default());
                } else if !is_array && segs.as_slice() == ["plugins"] {
                    out.saw_plugins_section = true;
                } else if !is_array && segs.len() >= 2 && segs[0] == "plugins" {
                    out.saw_plugins_section = true;
                    out.plugins.push((segs[1].clone(), None));
                } else if !is_array && segs.len() == 2 && segs[0] == "marketplaces" {
                    out.marketplaces.push((segs[1].clone(), None));
                }
                current_table = segs;
            }
            while pos < tokens.len() && tokens[pos] != Token::Newline {
                pos += 1;
            }
            continue;
        }

        let Some(key) = parse_key_segments(&tokens, &mut pos) else {
            while pos < tokens.len() && tokens[pos] != Token::Newline {
                pos += 1;
            }
            continue;
        };
        if tokens.get(pos) != Some(&Token::Equals) {
            while pos < tokens.len() && tokens[pos] != Token::Newline {
                pos += 1;
            }
            continue;
        }
        pos += 1;
        let val = parse_value(&tokens, &mut pos, 0);

        if current_table.as_slice() == ["skills", "config"] {
            if let Some(rule) = active_rule.as_mut() {
                match (key.as_slice(), val) {
                    ([k], TomlVal::Str(s)) if k == "path" => rule.path = Some(s),
                    ([k], TomlVal::Str(s)) if k == "name" => rule.name = Some(s),
                    ([k], TomlVal::Bool(b)) if k == "enabled" => rule.enabled = Some(b),
                    _ => {}
                }
            }
        } else if current_table.len() == 2 && current_table[0] == "plugins" {
            if let ([k], TomlVal::Bool(enabled)) = (key.as_slice(), val)
                && k == "enabled"
            {
                out.plugins.push((current_table[1].clone(), Some(enabled)));
            }
        } else if current_table.as_slice() == ["plugins"] {
            match (key.as_slice(), val) {
                ([plugin_id, field], TomlVal::Bool(enabled)) if field == "enabled" => {
                    out.plugins.push((plugin_id.clone(), Some(enabled)));
                }
                ([plugin_id], TomlVal::Table(entries)) => {
                    out.plugins.push((plugin_id.clone(), None));
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Bool(enabled)) = (sub_k.as_slice(), sub_v)
                            && field == "enabled"
                        {
                            out.plugins.push((plugin_id.clone(), Some(enabled)));
                        }
                    }
                }
                ([plugin_id, _, ..], _) => {
                    out.plugins.push((plugin_id.clone(), None));
                }
                _ => {}
            }
        } else if current_table.len() == 2 && current_table[0] == "projects" {
            if let ([k], TomlVal::Str(level)) = (key.as_slice(), val)
                && k == "trust_level"
            {
                out.projects
                    .push((current_table[1].clone(), level == "trusted"));
            }
        } else if current_table.as_slice() == ["projects"] {
            match (key.as_slice(), val) {
                ([proj_path, field], TomlVal::Str(level)) if field == "trust_level" => {
                    out.projects.push((proj_path.clone(), level == "trusted"));
                }
                ([proj_path], TomlVal::Table(entries)) => {
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Str(level)) = (sub_k.as_slice(), sub_v)
                            && field == "trust_level"
                        {
                            out.projects.push((proj_path.clone(), level == "trusted"));
                        }
                    }
                }
                _ => {}
            }
        } else if current_table.len() == 2 && current_table[0] == "marketplaces" {
            if let ([k], TomlVal::Str(source)) = (key.as_slice(), val)
                && k == "source"
            {
                out.marketplaces
                    .push((current_table[1].clone(), Some(source)));
            }
        } else if current_table.as_slice() == ["marketplaces"] {
            match (key.as_slice(), val) {
                ([mp_name, field], TomlVal::Str(source)) if field == "source" => {
                    out.marketplaces.push((mp_name.clone(), Some(source)));
                }
                ([mp_name], TomlVal::Table(entries)) => {
                    let mut found_src = None;
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Str(source)) = (sub_k.as_slice(), sub_v)
                            && field == "source"
                        {
                            found_src = Some(source);
                        }
                    }
                    out.marketplaces.push((mp_name.clone(), found_src));
                }
                _ => {}
            }
        } else if current_table.is_empty() {
            match (key.as_slice(), val) {
                ([a, b], array_val) if a == "skills" && b == "config" => {
                    extract_inline_rules(array_val, home, &mut out.rules);
                }
                ([a], TomlVal::Table(entries)) if a == "skills" => {
                    for (sub_k, sub_v) in entries {
                        if sub_k.as_slice() == ["config"] {
                            extract_inline_rules(sub_v, home, &mut out.rules);
                        }
                    }
                }
                ([a, plugin_id, field], TomlVal::Bool(enabled))
                    if a == "plugins" && field == "enabled" =>
                {
                    out.saw_plugins_section = true;
                    out.plugins.push((plugin_id.clone(), Some(enabled)));
                }
                ([a, plugin_id], TomlVal::Table(entries)) if a == "plugins" => {
                    out.saw_plugins_section = true;
                    out.plugins.push((plugin_id.clone(), None));
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Bool(enabled)) = (sub_k.as_slice(), sub_v)
                            && field == "enabled"
                        {
                            out.plugins.push((plugin_id.clone(), Some(enabled)));
                        }
                    }
                }
                ([a, plugin_id, _, ..], _) if a == "plugins" => {
                    out.saw_plugins_section = true;
                    out.plugins.push((plugin_id.clone(), None));
                }
                ([a], table_val) if a == "plugins" => {
                    out.saw_plugins_section = true;
                    extract_inline_plugins(table_val, &mut out.plugins);
                }
                ([a, proj_path, field], TomlVal::Str(level))
                    if a == "projects" && field == "trust_level" =>
                {
                    out.projects.push((proj_path.clone(), level == "trusted"));
                }
                ([a, proj_path], TomlVal::Table(entries)) if a == "projects" => {
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Str(level)) = (sub_k.as_slice(), sub_v)
                            && field == "trust_level"
                        {
                            out.projects.push((proj_path.clone(), level == "trusted"));
                        }
                    }
                }
                ([a], table_val) if a == "projects" => {
                    extract_inline_projects(table_val, &mut out.projects);
                }
                ([a, mp_name, field], TomlVal::Str(source))
                    if a == "marketplaces" && field == "source" =>
                {
                    out.marketplaces.push((mp_name.clone(), Some(source)));
                }
                ([a, mp_name], TomlVal::Table(entries)) if a == "marketplaces" => {
                    let mut found_src = None;
                    for (sub_k, sub_v) in entries {
                        if let ([field], TomlVal::Str(source)) = (sub_k.as_slice(), sub_v)
                            && field == "source"
                        {
                            found_src = Some(source);
                        }
                    }
                    out.marketplaces.push((mp_name.clone(), found_src));
                }
                ([a], table_val) if a == "marketplaces" => {
                    extract_inline_marketplaces(table_val, &mut out.marketplaces);
                }
                _ => {}
            }
        } else if current_table.as_slice() == ["skills"] && key.as_slice() == ["config"] {
            extract_inline_rules(val, home, &mut out.rules);
        }

        while pos < tokens.len() && tokens[pos] != Token::Newline {
            pos += 1;
        }
    }

    if let Some(prev) = active_rule.take()
        && let Some(rule) = prev.finish(home)
    {
        out.rules.push(rule);
    }
    out
}

#[cfg(test)]
mod tests {
    fn toml_path(path: &std::path::Path) -> String {
        let quoted = serde_json::to_string(&path.to_string_lossy()).unwrap();
        quoted[1..quoted.len() - 1].to_owned()
    }

    use super::*;
    use std::collections::BTreeMap;

    fn write_skill(dir: &Path, name: &str, desc: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let skill_md = dir.join("SKILL.md");
        std::fs::write(
            &skill_md,
            format!("---\nname: {name}\ndescription: {desc}\n---\nbody\n"),
        )
        .unwrap();
        skill_md
    }

    #[test]
    fn skips_disabled_project_copy_and_returns_enabled_user_copy_matching_codex_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let proj_codex_md = write_skill(
            &repo.join(".codex/skills/dup-skill"),
            "dup-skill",
            "project codex copy",
        );
        write_skill(
            &codex_home.join("skills/dup-skill"),
            "dup-skill",
            "user codex copy",
        );

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        // Before disabling, project copy takes precedence over user copy.
        let before = find(&repo, "dup-skill", &env).unwrap().unwrap();
        assert_eq!(before.description, "project codex copy");

        // Disabling the project copy via non-canonical or canonical path selects the user copy.
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "# Disabled by Codex CLI\n[[skills.config]]\npath = \"{}\"\nenabled = false\n",
                toml_path(&proj_codex_md)
            ),
        )
        .unwrap();
        let after = find(&repo, "dup-skill", &env).unwrap().unwrap();
        assert_eq!(after.description, "user codex copy");
        assert_eq!(
            Path::new(&after.directory),
            codex_home.join("skills/dup-skill").canonicalize().unwrap()
        );

        // Project-local `.codex/config.toml` cannot disable user skills, matching Codex CLI.
        std::fs::write(
            repo.join(".codex/config.toml"),
            "[[skills.config]]\nname = \"dup-skill\"\nenabled = false\n",
        )
        .unwrap();
        let still_user = find(&repo, "dup-skill", &env).unwrap().unwrap();
        assert_eq!(still_user.description, "user codex copy");

        // Disabling all copies by name returns None; re-enabling user copy by path restores it.
        std::fs::write(
            codex_home.join("config.toml"),
            "[[skills.config]]\nname = \"dup-skill\"\nenabled = false\n",
        )
        .unwrap();
        assert!(find(&repo, "dup-skill", &env).unwrap().is_none());

        let user_md = codex_home
            .join("skills/dup-skill/SKILL.md")
            .canonicalize()
            .unwrap();
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "[skills]\nconfig = [\n  {{ name = 'dup-skill', enabled = false }},\n  {{ path = '{}', enabled = true }},\n]\n",
                user_md.display()
            ),
        )
        .unwrap();
        let reenabled = find(&repo, "dup-skill", &env).unwrap().unwrap();
        assert_eq!(reenabled.description, "user codex copy");
    }

    #[test]
    fn sorts_same_scope_roots_by_canonical_path_like_codex_skills_list() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let sub = repo.join("packages/sub");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        write_skill(
            &sub.join(".codex/skills/order-skill"),
            "order-skill",
            "sub .codex",
        );
        write_skill(
            &repo.join(".codex/skills/order-skill"),
            "order-skill",
            "repo .codex",
        );
        let proj_agents_md = write_skill(
            &repo.join(".agents/skills/order-skill"),
            "order-skill",
            "repo .agents",
        );
        write_skill(
            &home.join(".codex/skills/order-skill"),
            "order-skill",
            "home .codex",
        );
        write_skill(
            &home.join(".agents/skills/order-skill"),
            "order-skill",
            "home .agents",
        );

        let env = AgentEnvironment(BTreeMap::from([(
            "HOME".into(),
            home.to_string_lossy().into_owned(),
        )]));

        // `repo/.agents` < `repo/.codex` < `repo/packages/sub/.codex`
        assert_eq!(
            find(&sub, "order-skill", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo .agents"
        );

        // Disable `repo/.agents` -> `repo/.codex` wins over `sub/.codex`.
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            format!(
                "[[skills.config]]\npath = \"{}\"\nenabled = false\n",
                toml_path(&proj_agents_md)
            ),
        )
        .unwrap();
        assert_eq!(
            find(&sub, "order-skill", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo .codex"
        );
    }

    #[test]
    fn discovers_multi_level_symlinked_and_nested_codex_skills_before_user_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        // Depth 4, 5, and 6 (up to Codex CLI's `MAX_SCAN_DEPTH = 6`) in project `.codex/skills`
        // must beat top-level user copies in `$CODEX_HOME/skills`.
        for (rel, name, desc) in [
            ("a/b/c/deep3", "deep3", "repo-depth3"),
            ("a/b/c/d/deep4", "deep4", "repo-depth4"),
            ("a/b/c/d/e/deep5", "deep5", "repo-depth5"),
            ("a/b/c/d/e/f/deep6", "deep6", "repo-depth6"),
        ] {
            write_skill(&repo.join(".codex/skills").join(rel), name, desc);
            write_skill(
                &codex_home.join("skills").join(name),
                name,
                &format!("user-{name}"),
            );
        }

        // Symlinked category directory + self-cycle protection inside `.codex/skills`.
        let shared_skill = repo.join("shared-catalog/cat/sym-skill");
        write_skill(&shared_skill, "sym-skill", "repo-sym");
        write_skill(
            &codex_home.join("skills/sym-skill"),
            "sym-skill",
            "user-sym",
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                repo.join("shared-catalog/cat"),
                repo.join(".codex/skills/linked-cat"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                repo.join(".codex/skills"),
                repo.join("shared-catalog/cat/loop-back"),
            )
            .unwrap();
        }

        // Child skill nested beneath a directory that already has its own `SKILL.md`.
        write_skill(
            &repo.join(".codex/skills/parent-skill"),
            "parent-skill",
            "repo-parent",
        );
        write_skill(
            &repo.join(".codex/skills/parent-skill/sub/nested-child"),
            "nested-child",
            "repo-nested-child",
        );
        write_skill(
            &codex_home.join("skills/nested-child"),
            "nested-child",
            "user-nested-child",
        );

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        assert_eq!(
            find(&repo, "deep3", &env).unwrap().unwrap().description,
            "repo-depth3"
        );
        assert_eq!(
            find(&repo, "deep4", &env).unwrap().unwrap().description,
            "repo-depth4"
        );
        assert_eq!(
            find(&repo, "deep5", &env).unwrap().unwrap().description,
            "repo-depth5"
        );
        // Beyond depth 6 (7 components), Codex CLI skips the repo entry and falls back to user.
        assert_eq!(
            find(&repo, "deep6", &env).unwrap().unwrap().description,
            "user-deep6"
        );
        #[cfg(unix)]
        assert_eq!(
            find(&repo, "sym-skill", &env).unwrap().unwrap().description,
            "repo-sym"
        );
        assert_eq!(
            find(&repo, "nested-child", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo-nested-child"
        );
    }

    #[test]
    fn does_not_treat_directory_alias_as_command_name_when_frontmatter_differs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        write_skill(
            &repo.join(".codex/skills/cat/target-skill"),
            "different-skill",
            "repo-different-skill",
        );
        write_skill(
            &repo.join(".codex/skills/top-alias"),
            "another-skill",
            "repo-another-skill",
        );
        let nameless_dir = repo.join(".codex/skills/cat/no-frontmatter-name");
        std::fs::create_dir_all(&nameless_dir).unwrap();
        std::fs::write(
            nameless_dir.join("SKILL.md"),
            "---\ndescription: repo-folder-fallback\n---\nbody\n",
        )
        .unwrap();

        write_skill(
            &codex_home.join("skills/target-skill"),
            "target-skill",
            "user-actual-target",
        );
        write_skill(
            &codex_home.join("skills/top-alias"),
            "top-alias",
            "user-actual-top",
        );

        #[cfg(unix)]
        {
            let ext_named = repo.join("external-skills/real-named");
            write_skill(&ext_named, "real-named", "repo-real-named");
            std::os::unix::fs::symlink(&ext_named, repo.join(".codex/skills/symlink-alias-named"))
                .unwrap();
            write_skill(
                &codex_home.join("skills/symlink-alias-named"),
                "symlink-alias-named",
                "user-symlink-alias-named",
            );

            let ext_nameless = repo.join("external-skills/real-nameless");
            std::fs::create_dir_all(&ext_nameless).unwrap();
            std::fs::write(
                ext_nameless.join("SKILL.md"),
                "---\ndescription: repo-real-nameless\n---\nbody\n",
            )
            .unwrap();
            std::os::unix::fs::symlink(
                &ext_nameless,
                repo.join(".codex/skills/symlink-alias-nameless"),
            )
            .unwrap();
            write_skill(
                &codex_home.join("skills/symlink-alias-nameless"),
                "symlink-alias-nameless",
                "user-symlink-alias-nameless",
            );
        }

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        // Requesting `target-skill` or `top-alias` must NOT open the unrelated repo skills
        // whose directories happen to share those names.
        assert_eq!(
            find(&repo, "target-skill", &env)
                .unwrap()
                .unwrap()
                .description,
            "user-actual-target"
        );
        assert_eq!(
            find(&repo, "top-alias", &env).unwrap().unwrap().description,
            "user-actual-top"
        );
        // Requesting the actual frontmatter `name` resolves the repo skill, and skills
        // without frontmatter `name:` still fall back to their directory name.
        assert_eq!(
            find(&repo, "different-skill", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo-different-skill"
        );
        assert_eq!(
            find(&repo, "no-frontmatter-name", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo-folder-fallback"
        );
        #[cfg(unix)]
        {
            assert_eq!(
                find(&repo, "symlink-alias-named", &env)
                    .unwrap()
                    .unwrap()
                    .description,
                "user-symlink-alias-named"
            );
            assert_eq!(
                find(&repo, "symlink-alias-nameless", &env)
                    .unwrap()
                    .unwrap()
                    .description,
                "user-symlink-alias-nameless"
            );
            assert_eq!(
                find(&repo, "real-named", &env)
                    .unwrap()
                    .unwrap()
                    .description,
                "repo-real-named"
            );
            assert_eq!(
                find(&repo, "real-nameless", &env)
                    .unwrap()
                    .unwrap()
                    .description,
                "repo-real-nameless"
            );
        }

        // `[[skills.config]] name = "target-skill"` disables `target-skill`, not `different-skill`.
        std::fs::write(
            codex_home.join("config.toml"),
            "[[skills.config]]\nname = \"target-skill\"\nenabled = false\n",
        )
        .unwrap();
        assert!(find(&repo, "target-skill", &env).unwrap().is_none());
        assert_eq!(
            find(&repo, "different-skill", &env)
                .unwrap()
                .unwrap()
                .description,
            "repo-different-skill"
        );
    }

    #[test]
    fn strips_yaml_comments_after_skill_name_without_opening_wrong_copy() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let write_raw = |dir: &Path, body: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
        };

        // 1. Repo directories whose `SKILL.md` declares a DIFFERENT skill name followed by a YAML
        //    comment (unquoted, double-quoted, single-quoted, block header, multiline plain, or
        //    malformed quote) must NOT impersonate their directory slug and shadow the user skill.
        write_raw(
            &repo.join(".codex/skills/unquoted-target"),
            "---\nname: repo-other-unquoted # inline comment\ndescription: wrong-repo-unquoted\n---\nbody\n",
        );
        write_raw(
            &repo.join(".codex/skills/double-target"),
            "---\nname: \"repo-other-double\" # inline comment\ndescription: wrong-repo-double\n---\nbody\n",
        );
        write_raw(
            &repo.join(".codex/skills/single-target"),
            "---\nname: 'repo-other-single' # inline comment\ndescription: wrong-repo-single\n---\nbody\n",
        );
        write_raw(
            &repo.join(".codex/skills/block-target"),
            "---\nname: >- # header comment\n  repo-other-block\ndescription: wrong-repo-block\n---\nbody\n",
        );
        write_raw(
            &repo.join(".codex/skills/multiline-target"),
            "---\nname: # first-line comment\n  # indented comment\n  repo-other-multiline # trailing comment\ndescription: wrong-repo-multiline\n---\nbody\n",
        );
        write_raw(
            &repo.join(".codex/skills/broken-quote-target"),
            "---\nname: \"unclosed-skill # inline comment\ndescription: wrong-repo-broken\n---\nbody\n",
        );

        for slug in [
            "unquoted-target",
            "double-target",
            "single-target",
            "block-target",
            "multiline-target",
            "broken-quote-target",
        ] {
            write_skill(
                &codex_home.join("skills").join(slug),
                slug,
                &format!("user-{slug}"),
            );
        }

        // 2. Conversely, a repo skill in a custom folder whose `name:` has a trailing YAML comment
        //    must still resolve under its parsed command name ahead of the user copy, with clean
        //    metadata free of `# ...`.
        write_raw(
            &repo.join(".codex/skills/custom-folder"),
            "---\nname: commented-repo-skill # repo override comment\ndescription: repo-commented-desc # desc comment\n---\nbody\n",
        );
        write_skill(
            &codex_home.join("skills/commented-repo-skill"),
            "commented-repo-skill",
            "user-commented-fallback",
        );

        // 3. `name: # comment` (null scalar) falls back to the canonical directory slug.
        write_raw(
            &repo.join(".codex/skills/empty-comment-slug"),
            "---\nname: # empty name with comment\ndescription: repo-empty-comment\n---\nbody\n",
        );

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        for slug in [
            "unquoted-target",
            "double-target",
            "single-target",
            "block-target",
            "multiline-target",
            "broken-quote-target",
        ] {
            let resolved = find(&repo, slug, &env).unwrap().unwrap();
            assert_eq!(resolved.description, format!("user-{slug}"), "{slug}");
        }

        for (actual_name, expected_desc) in [
            ("repo-other-unquoted", "wrong-repo-unquoted"),
            ("repo-other-double", "wrong-repo-double"),
            ("repo-other-single", "wrong-repo-single"),
            ("repo-other-block", "wrong-repo-block"),
            ("repo-other-multiline", "wrong-repo-multiline"),
        ] {
            let resolved = find(&repo, actual_name, &env).unwrap().unwrap();
            assert_eq!(resolved.name, actual_name);
            assert_eq!(resolved.description, expected_desc);
        }

        let commented = find(&repo, "commented-repo-skill", &env).unwrap().unwrap();
        assert_eq!(commented.name, "commented-repo-skill");
        assert_eq!(commented.description, "repo-commented-desc");

        let empty_comment = find(&repo, "empty-comment-slug", &env).unwrap().unwrap();
        assert_eq!(empty_comment.name, "empty-comment-slug");
        assert_eq!(empty_comment.description, "repo-empty-comment");
    }

    #[test]
    fn matches_codex_directory_selection_for_yaml_anchors_and_spaced_display_names() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let write_raw = |dir: &Path, body: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
        };

        // 1. Project skill declares `name: &id001 anchored` while user also installs `/anchored`:
        //    both `skills/list` and cold `find` must select the project directory.
        let repo_anchored = repo.join(".codex/skills/anchored");
        let user_anchored = codex_home.join("skills/anchored");
        write_raw(
            &repo_anchored,
            "---\nname: &id001 anchored\ndescription: repo anchored copy\n---\nbody\n",
        );
        write_raw(
            &user_anchored,
            "---\nname: anchored\ndescription: user anchored copy\n---\nbody\n",
        );

        // 2. Project directory `space-title` declares `name: Release Tools` (contains whitespace,
        //    so Codex does not expose it as `/space-title`), while user installs `/space-title`:
        //    cold `find` must NOT fall back to the directory slug and must select the user directory.
        let repo_space_title = repo.join(".codex/skills/space-title");
        let user_space_title = codex_home.join("skills/space-title");
        write_raw(
            &repo_space_title,
            "---\nname: Release Tools\ndescription: repo release tools copy\n---\nbody\n",
        );
        write_raw(
            &user_space_title,
            "---\nname: space-title\ndescription: user space-title copy\n---\nbody\n",
        );

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        let resolved_anchored = find(&repo, "anchored", &env).unwrap().unwrap();
        assert_eq!(
            PathBuf::from(&resolved_anchored.directory),
            repo_anchored.canonicalize().unwrap()
        );
        assert_eq!(resolved_anchored.name, "anchored");
        assert_eq!(resolved_anchored.description, "repo anchored copy");

        let resolved_space_title = find(&repo, "space-title", &env).unwrap().unwrap();
        assert_eq!(
            PathBuf::from(&resolved_space_title.directory),
            user_space_title.canonicalize().unwrap()
        );
        assert_eq!(resolved_space_title.name, "space-title");
        assert_eq!(resolved_space_title.description, "user space-title copy");
    }

    #[test]
    fn revalidates_cached_skill_paths_after_branch_switch_or_rename_and_supports_quoted_keys() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git/refs/heads")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/branch-a\n").unwrap();
        std::fs::write(
            repo.join(".git/refs/heads/branch-a"),
            "1111111111111111111111111111111111111111\n",
        )
        .unwrap();
        std::fs::write(
            repo.join(".git/refs/heads/branch-b"),
            "2222222222222222222222222222222222222222\n",
        )
        .unwrap();

        let shared_repo_dir = repo.join(".codex/skills/shared-check");
        let user_team_dir = codex_home.join("skills/team-check");
        std::fs::create_dir_all(&shared_repo_dir).unwrap();
        std::fs::create_dir_all(&user_team_dir).unwrap();
        let shared_md = shared_repo_dir.join("SKILL.md");
        std::fs::write(
            &shared_md,
            "---\nname: team-check\ndescription: repo team check on branch A\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(
            user_team_dir.join("SKILL.md"),
            "---\nname: team-check\ndescription: user team check\n---\nbody\n",
        )
        .unwrap();

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
        ]));

        let cache = std::sync::Mutex::new(CommandSkillCache::default());
        CommandSkillCache::record_blocking(
            &cache,
            "codex",
            &repo,
            &env,
            HashMap::from([(
                "team-check".into(),
                NativeSkillEntry {
                    path: shared_md
                        .canonicalize()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    plugin_id: None,
                    scope: Some("repo".into()),
                },
            )]),
        );

        // On branch A, the cached path is valid and points to the repo copy.
        let cached = CommandSkillCache::lookup_blocking(&cache, "codex", &repo, &env, "team-check")
            .expect("cached on branch A");
        let verified_a = inspect_verified_native_path(
            "codex",
            &repo,
            &env,
            &cached.entry,
            "team-check",
            cached.stamp,
        )
        .expect("valid on branch A");
        assert_eq!(
            PathBuf::from(&verified_a.directory),
            shared_repo_dir.canonicalize().unwrap()
        );

        // Case 1: Even BEFORE `.git/HEAD` changes (e.g. working-tree edit or open session path),
        // renaming the project skill to `lint-check` rejects the stale path for `team-check`.
        std::fs::write(
            &shared_md,
            "---\nname: lint-check\ndescription: repo lint check on branch B\n---\nbody\n",
        )
        .unwrap();
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &cached.entry,
                "team-check",
                cached.stamp,
            )
            .is_none()
        );
        let fallback_user = find(&repo, "team-check", &env).unwrap().unwrap();
        assert_eq!(
            PathBuf::from(&fallback_user.directory),
            user_team_dir.canonicalize().unwrap()
        );

        // Case 2: Switching `.git/HEAD` to `branch-b` also invalidates `CommandSkillCache` directly.
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/branch-b\n").unwrap();
        assert!(
            CommandSkillCache::lookup_blocking(&cache, "codex", &repo, &env, "team-check")
                .is_none()
        );

        // Case 3: Quoted YAML key `"name": quoted-key` resolves project copy ahead of user copy.
        let repo_quoted = repo.join(".codex/skills/quoted-dir");
        let user_quoted = codex_home.join("skills/quoted-key");
        std::fs::create_dir_all(&repo_quoted).unwrap();
        std::fs::create_dir_all(&user_quoted).unwrap();
        std::fs::write(
            repo_quoted.join("SKILL.md"),
            "---\n\"name\": quoted-key\ndescription: repo quoted key\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(
            user_quoted.join("SKILL.md"),
            "---\nname: quoted-key\ndescription: user quoted key\n---\nbody\n",
        )
        .unwrap();
        let resolved_quoted = find(&repo, "quoted-key", &env).unwrap().unwrap();
        assert_eq!(
            PathBuf::from(&resolved_quoted.directory),
            repo_quoted.canonicalize().unwrap()
        );
    }

    #[test]
    fn preserves_plugin_namespace_for_cached_and_cold_codex_and_traex_skills() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let traex_home = home.join(".trae");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        // Install two versions of `doc-tools@local-mp` so cold lookup also verifies semver selection.
        for (ver, desc_suffix) in [("0.1.0", "old"), ("0.2.0", "active")] {
            let root = codex_home
                .join("plugins/cache/local-mp/doc-tools")
                .join(ver);
            std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
            std::fs::write(
                root.join(".codex-plugin/plugin.json"),
                format!(r#"{{"name":"doc-tools","version":"{ver}","skills":"./skills/"}}"#),
            )
            .unwrap();
            write_skill(
                &root.join("skills/format-doc"),
                "format-doc",
                &format!("Format doc {desc_suffix}"),
            );
            write_skill(
                &root.join("skills/spreadsheets"),
                "\"Spreadsheets\"",
                &format!("Spreadsheets {desc_suffix}"),
            );
            std::fs::create_dir_all(root.join("skills/large-guide")).unwrap();
            std::fs::write(
                root.join("skills/large-guide/SKILL.md"),
                format!(
                    "---\nname: large-guide\ndescription: Large {desc_suffix}\n---\n{}\n",
                    "x".repeat(72 * 1024)
                ),
            )
            .unwrap();
        }
        std::fs::write(
            codex_home.join("config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n",
        )
        .unwrap();

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
            (
                "TRAEX_HOME".into(),
                traex_home.to_string_lossy().into_owned(),
            ),
        ]));

        let active_plugin_root = codex_home
            .join("plugins/cache/local-mp/doc-tools/0.2.0")
            .canonicalize()
            .unwrap();
        let format_doc_dir = active_plugin_root.join("skills/format-doc");
        let spreadsheets_dir = active_plugin_root.join("skills/spreadsheets");

        // 1) Cold lookup BEFORE `AgentCommands` resolves both `doc-tools:format-doc` and
        //    mixed-case `doc-tools:Spreadsheets` from the active `0.2.0` plugin directory.
        let cold_format = find(&repo, "doc-tools:format-doc", &env)
            .unwrap()
            .expect("cold plugin lookup");
        assert_eq!(cold_format.name, "format-doc");
        assert_eq!(cold_format.description, "Format doc active");
        assert_eq!(PathBuf::from(&cold_format.directory), format_doc_dir);

        let cold_sheets = find(&repo, "doc-tools:Spreadsheets", &env)
            .unwrap()
            .expect("cold mixed-case plugin lookup");
        assert_eq!(cold_sheets.name, "Spreadsheets");
        assert_eq!(PathBuf::from(&cold_sheets.directory), spreadsheets_dir);

        let large_dir = active_plugin_root.join("skills/large-guide");
        let cold_large = find(&repo, "doc-tools:large-guide", &env)
            .unwrap()
            .expect("cold >64 KiB plugin SKILL.md lookup");
        assert_eq!(cold_large.description, "Large active");
        assert_eq!(PathBuf::from(&cold_large.directory), large_dir);
        let verified_large = inspect_verified_native_path(
            "codex",
            &repo,
            &env,
            &NativeSkillEntry {
                path: large_dir.join("SKILL.md").to_string_lossy().into_owned(),
                plugin_id: Some("doc-tools@local-mp".into()),
                scope: Some("user".into()),
            },
            "doc-tools:large-guide",
            None,
        )
        .expect("verified >64 KiB plugin SKILL.md lookup");
        assert_eq!(PathBuf::from(&verified_large.directory), large_dir);

        // 2) Cached / open-session verification preserves the `doc-tools:` namespace when
        //    `SKILL.md` declares `name: format-doc`.
        let cache = std::sync::Mutex::new(CommandSkillCache::default());
        let format_entry = NativeSkillEntry {
            path: format_doc_dir
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            plugin_id: Some("doc-tools@local-mp".into()),
            scope: Some("user".into()),
        };
        CommandSkillCache::record_blocking(
            &cache,
            "codex",
            &repo,
            &env,
            HashMap::from([("doc-tools:format-doc".into(), format_entry.clone())]),
        );
        let cached = CommandSkillCache::lookup_blocking(
            &cache,
            "codex",
            &repo,
            &env,
            "doc-tools:format-doc",
        )
        .expect("cached plugin entry");
        let verified = inspect_verified_native_path(
            "codex",
            &repo,
            &env,
            &cached.entry,
            "doc-tools:format-doc",
            cached.stamp,
        )
        .expect("plugin namespace must validate against unprefixed SKILL.md name");
        assert_eq!(verified.name, "format-doc");
        assert_eq!(PathBuf::from(&verified.directory), format_doc_dir);

        // 3) Traex plugin skill where `skills/list` omits `pluginId` (`None`) still validates via
        //    `.codex-plugin/plugin.json` and resolves on cold lookup via `.active-version`.
        let traex_plugin_base = traex_home.join("plugins/cache/traex-mp/ai-contribution");
        let traex_v1 = traex_plugin_base.join("0.3.1");
        let traex_v2 = traex_plugin_base.join("0.9.0");
        for (dir, ver) in [(&traex_v1, "0.3.1"), (&traex_v2, "0.9.0")] {
            std::fs::create_dir_all(dir.join(".codex-plugin")).unwrap();
            std::fs::write(
                dir.join(".codex-plugin/plugin.json"),
                format!(r#"{{"name":"ai-contribution","version":"{ver}"}}"#),
            )
            .unwrap();
            write_skill(
                &dir.join("skills/check-hook"),
                "check-hook",
                &format!("traex {ver}"),
            );
        }
        std::fs::write(traex_plugin_base.join(".active-version"), "0.3.1\n").unwrap();
        let traex_entry = NativeSkillEntry {
            path: traex_v1
                .join("skills/check-hook/SKILL.md")
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("user".into()),
        };
        let traex_verified = inspect_verified_native_path(
            "traex",
            &repo,
            &env,
            &traex_entry,
            "ai-contribution:check-hook",
            None,
        )
        .expect("traex plugin without pluginId must validate via manifest");
        assert_eq!(traex_verified.description, "traex 0.3.1");
        let traex_cold = find_traex_plugin_in_home(
            &traex_home,
            "ai-contribution:check-hook",
            &ConfigState::default(),
        )
        .unwrap()
        .expect("traex cold plugin lookup");
        assert_eq!(traex_cold.description, "traex 0.3.1");

        // 4) Repo skill inside a plugin's own Git repository is NOT treated as plugin-namespaced.
        std::fs::create_dir_all(repo.join(".codex-plugin")).unwrap();
        std::fs::write(
            repo.join(".codex-plugin/plugin.json"),
            r#"{"name":"repo-plugin","version":"0.1.0"}"#,
        )
        .unwrap();
        let repo_helper_md =
            write_skill(&repo.join(".codex/skills/helper"), "helper", "repo helper");
        let repo_helper_entry = NativeSkillEntry {
            path: repo_helper_md
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("repo".into()),
        };
        assert!(
            inspect_verified_native_path("codex", &repo, &env, &repo_helper_entry, "helper", None)
                .is_some()
        );
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &repo_helper_entry,
                "repo-plugin:helper",
                None
            )
            .is_none()
        );

        // 5) Disabling the plugin in `config.toml` or renaming `SKILL.md` rejects the cached path.
        std::fs::write(
            codex_home.join("config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = false\n",
        )
        .unwrap();
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                cached.stamp,
            )
            .is_none()
        );
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_none());

        std::fs::write(
            codex_home.join("config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n",
        )
        .unwrap();
        write_skill(&format_doc_dir, "lint-doc", "renamed plugin skill");
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                cached.stamp,
            )
            .is_none()
        );
    }

    #[test]
    fn honors_codex_project_trust_plugin_overrides_and_traex_marketplace_enablement() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let traex_home = home.join(".trae");
        let repo = temp.path().join("repo");
        let sub = repo.join("packages/sub");
        std::fs::create_dir_all(repo.join(".git/worktrees/wt")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        // Linked Git worktree whose `.git` file points back to `repo/.git` via `commondir`.
        let worktree = temp.path().join("wt");
        std::fs::create_dir_all(worktree.join(".codex")).unwrap();
        std::fs::write(repo.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", repo.join(".git/worktrees/wt").display()),
        )
        .unwrap();

        let plugin_root = codex_home.join("plugins/cache/local-mp/doc-tools/0.1.0");
        std::fs::create_dir_all(plugin_root.join(".codex-plugin")).unwrap();
        std::fs::write(
            plugin_root.join(".codex-plugin/plugin.json"),
            r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
        )
        .unwrap();
        write_skill(
            &plugin_root.join("skills/format-doc"),
            "format-doc",
            "Codex plugin format doc",
        );
        let canon_format_dir = plugin_root
            .join("skills/format-doc")
            .canonicalize()
            .unwrap();
        let format_entry = NativeSkillEntry {
            path: canon_format_dir
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            plugin_id: Some("doc-tools@local-mp".into()),
            scope: Some("user".into()),
        };

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
            (
                "TRAEX_HOME".into(),
                traex_home.to_string_lossy().into_owned(),
            ),
        ]));

        // --- Part 1: Codex global disabled + project enabled ---
        std::fs::create_dir_all(repo.join(".codex")).unwrap();
        std::fs::write(
            codex_home.join("config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = false\n",
        )
        .unwrap();
        // Self-trust inside `.codex/config.toml` must be ignored when repo is untrusted!
        let canon_repo = repo.canonicalize().unwrap();
        std::fs::write(
            repo.join(".codex/config.toml"),
            format!(
                "[projects.\"{}\"]\ntrust_level = \"trusted\"\n[plugins.\"doc-tools@local-mp\"]\nenabled = true\n",
                toml_path(&canon_repo)
            ),
        )
        .unwrap();
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_none());
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None
            )
            .is_none()
        );

        // Once user `config.toml` marks `repo` trusted, both `repo`, `sub`, and linked `worktree`
        // honor `.codex/config.toml` enabling the plugin!
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "[plugins.\"doc-tools@local-mp\"]\nenabled = false\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                toml_path(&canon_repo)
            ),
        )
        .unwrap();
        std::fs::write(
            worktree.join(".codex/config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n",
        )
        .unwrap();
        for target_dir in [&repo, &sub, &worktree] {
            let cold = find(target_dir, "doc-tools:format-doc", &env)
                .unwrap()
                .expect("trusted project must enable plugin on cold lookup");
            assert_eq!(PathBuf::from(&cold.directory), canon_format_dir);
            let verified = inspect_verified_native_path(
                "codex",
                target_dir,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None,
            )
            .expect("trusted project must enable plugin on cached lookup");
            assert_eq!(PathBuf::from(&verified.directory), canon_format_dir);
        }

        // --- Part 2: Codex global enabled + trusted project disabled (vs untrusted) ---
        std::fs::write(
            repo.join(".codex/config.toml"),
            "[plugins.\"doc-tools@local-mp\"]\nenabled = false\n",
        )
        .unwrap();
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                toml_path(&canon_repo)
            ),
        )
        .unwrap();
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_none());
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None
            )
            .is_none()
        );

        // If the project is untrusted, its `enabled = false` is ignored and global `enabled = true` wins.
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "[plugins.\"doc-tools@local-mp\"]\nenabled = true\n[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
                toml_path(&canon_repo)
            ),
        )
        .unwrap();
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_some());
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None
            )
            .is_some()
        );

        // --- Part 3: TraeX dual-marketplace (`@local` disabled, `@team-market` enabled) ---
        for (mp_name, desc) in [
            ("local", "disabled local copy"),
            ("team-market", "enabled team copy"),
        ] {
            let root = traex_home
                .join("plugins/cache")
                .join(mp_name)
                .join("doc-tools/0.1.0");
            std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
            std::fs::write(
                root.join(".codex-plugin/plugin.json"),
                r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
            )
            .unwrap();
            write_skill(&root.join("skills/format-doc"), "format-doc", desc);
        }
        std::fs::write(
            traex_home.join("traecli.toml"),
            "[plugins.\"doc-tools@local\"]\nenabled = false\n[plugins.\"doc-tools@team-market\"]\nenabled = true\n",
        )
        .unwrap();
        let traex_state = load_effective_config_state("traex", &repo, &env);
        let traex_cold =
            find_traex_plugin_in_home(&traex_home, "doc-tools:format-doc", &traex_state)
                .unwrap()
                .expect("traex cold lookup must select enabled team-market copy");
        let expected_team_dir = traex_home
            .join("plugins/cache/team-market/doc-tools/0.1.0/skills/format-doc")
            .canonicalize()
            .unwrap();
        assert_eq!(traex_cold.description, "enabled team copy");
        assert_eq!(PathBuf::from(&traex_cold.directory), expected_team_dir);

        let local_traex_entry = NativeSkillEntry {
            path: traex_home
                .join("plugins/cache/local/doc-tools/0.1.0/skills/format-doc/SKILL.md")
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("user".into()),
        };
        let team_traex_entry = NativeSkillEntry {
            path: expected_team_dir
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("user".into()),
        };
        assert!(
            inspect_verified_native_path(
                "traex",
                &repo,
                &env,
                &local_traex_entry,
                "doc-tools:format-doc",
                None
            )
            .is_none()
        );
        assert!(
            inspect_verified_native_path(
                "traex",
                &repo,
                &env,
                &team_traex_entry,
                "doc-tools:format-doc",
                None
            )
            .is_some()
        );
    }

    #[test]
    fn plugin_table_defaults_to_enabled_and_traex_ignores_conflicting_config_toml() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let codex_home = home.join(".codex");
        let traex_home = home.join(".trae");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join(".codex")).unwrap();

        let plugin_root = codex_home.join("plugins/cache/review-local/doc-tools/0.1.0");
        std::fs::create_dir_all(plugin_root.join(".codex-plugin")).unwrap();
        std::fs::write(
            plugin_root.join(".codex-plugin/plugin.json"),
            r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
        )
        .unwrap();
        write_skill(
            &plugin_root.join("skills/format-doc"),
            "format-doc",
            "Default-enabled plugin skill",
        );
        let canon_format_dir = plugin_root
            .join("skills/format-doc")
            .canonicalize()
            .unwrap();
        let format_entry = NativeSkillEntry {
            path: canon_format_dir
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            plugin_id: Some("doc-tools@review-local".into()),
            scope: Some("user".into()),
        };

        let env = AgentEnvironment(BTreeMap::from([
            ("HOME".into(), home.to_string_lossy().into_owned()),
            (
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            ),
            (
                "TRAEX_HOME".into(),
                traex_home.to_string_lossy().into_owned(),
            ),
        ]));

        // 1) Empty `[plugins]` table (no plugin entry) keeps plugin disabled (`None`).
        std::fs::write(codex_home.join("config.toml"), "[plugins]\n").unwrap();
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_none());
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None,
            )
            .is_none()
        );

        // 2) `[plugins."doc-tools@review-local"]` (and inline equivalents) without `enabled`
        //    defaults to enabled = true on both cold and cached lookups.
        for cfg in [
            "[plugins.\"doc-tools@review-local\"]\n",
            "[plugins.\"doc-tools@review-local\".mcp]\nfoo = \"bar\"\n",
            "[plugins]\n\"doc-tools@review-local\" = {}\n",
            "plugins = { \"doc-tools@review-local\" = {} }\n",
        ] {
            std::fs::write(codex_home.join("config.toml"), cfg).unwrap();
            let cold = find(&repo, "doc-tools:format-doc", &env)
                .unwrap()
                .unwrap_or_else(|| panic!("expected cold match for {cfg:?}"));
            assert_eq!(PathBuf::from(&cold.directory), canon_format_dir);
            let verified = inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None,
            )
            .unwrap_or_else(|| panic!("expected verified match for {cfg:?}"));
            assert_eq!(PathBuf::from(&verified.directory), canon_format_dir);
        }

        // 3) User explicit `enabled = false` is NOT overridden by an empty `[plugins."id"]` table
        //    in a trusted project layer, matching Codex TOML table-merge semantics.
        let canon_repo = repo.canonicalize().unwrap();
        std::fs::write(
            codex_home.join("config.toml"),
            format!(
                "[plugins.\"doc-tools@review-local\"]\nenabled = false\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                toml_path(&canon_repo)
            ),
        )
        .unwrap();
        std::fs::write(
            repo.join(".codex/config.toml"),
            "[plugins.\"doc-tools@review-local\"]\n",
        )
        .unwrap();
        assert!(find(&repo, "doc-tools:format-doc", &env).unwrap().is_none());
        assert!(
            inspect_verified_native_path(
                "codex",
                &repo,
                &env,
                &format_entry,
                "doc-tools:format-doc",
                None,
            )
            .is_none()
        );

        // 4) TraeX coexisting `traecli.toml` and `config.toml` with opposite plugin toggles:
        //    `traecli.toml` is authoritative and `config.toml` never overrides plugin selection.
        for (mp_name, desc) in [
            ("local", "wrong local copy from config.toml"),
            (
                "team-market",
                "authoritative team-market copy from traecli.toml",
            ),
        ] {
            let root = traex_home
                .join("plugins/cache")
                .join(mp_name)
                .join("doc-tools/0.1.0");
            std::fs::create_dir_all(root.join(".codex-plugin")).unwrap();
            std::fs::write(
                root.join(".codex-plugin/plugin.json"),
                r#"{"name":"doc-tools","version":"0.1.0","skills":"./skills/"}"#,
            )
            .unwrap();
            write_skill(&root.join("skills/format-doc"), "format-doc", desc);
        }
        std::fs::write(
            traex_home.join("traecli.toml"),
            "[plugins.\"doc-tools@local\"]\nenabled = false\n[plugins.\"doc-tools@team-market\"]\nenabled = true\n",
        )
        .unwrap();
        std::fs::write(
            traex_home.join("config.toml"),
            "[plugins.\"doc-tools@local\"]\nenabled = true\n[plugins.\"doc-tools@team-market\"]\nenabled = false\n",
        )
        .unwrap();

        let traex_state = load_effective_config_state("traex", &repo, &env);
        let traex_cold =
            find_traex_plugin_in_home(&traex_home, "doc-tools:format-doc", &traex_state)
                .unwrap()
                .expect("traex cold lookup must use traecli.toml");
        let expected_team_dir = traex_home
            .join("plugins/cache/team-market/doc-tools/0.1.0/skills/format-doc")
            .canonicalize()
            .unwrap();
        assert_eq!(
            traex_cold.description,
            "authoritative team-market copy from traecli.toml"
        );
        assert_eq!(PathBuf::from(&traex_cold.directory), expected_team_dir);

        let local_traex_entry = NativeSkillEntry {
            path: traex_home
                .join("plugins/cache/local/doc-tools/0.1.0/skills/format-doc/SKILL.md")
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("user".into()),
        };
        let team_traex_entry = NativeSkillEntry {
            path: expected_team_dir
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            plugin_id: None,
            scope: Some("user".into()),
        };
        assert!(
            inspect_verified_native_path(
                "traex",
                &repo,
                &env,
                &local_traex_entry,
                "doc-tools:format-doc",
                None,
            )
            .is_none()
        );
        assert!(
            inspect_verified_native_path(
                "traex",
                &repo,
                &env,
                &team_traex_entry,
                "doc-tools:format-doc",
                None,
            )
            .is_some()
        );
    }
}
