//! Current installed-file metadata only, never an execution/availability decision.
//! Skill locations: <https://code.claude.com/docs/en/skills#choose-where-skills-load>
use anyhow::{Context, Result, bail};
use latte_work_protocol::SkillInfo;
use std::{
    io::Read,
    path::{Path, PathBuf},
};
const FILE_LIMIT: u64 = 64 * 1024;

pub(crate) fn read(path: &Path, limit: u64) -> Result<String> {
    let file = latte_work_platform::fs::open_regular_file(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        bail!("Skill 元数据超出读取范围");
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("Skill 元数据超出读取范围");
    }
    String::from_utf8(bytes).context("Skill 文件不是 UTF-8")
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrontmatterField {
    MissingOrNull,
    Scalar(String),
    Invalid,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum ContinuationMode {
    Block,
    Plain,
}

#[derive(Default)]
struct NodeProps {
    anchor: Option<String>,
    force_string: bool,
    force_null: bool,
}

fn is_valid_anchor_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '[' | ']' | '{' | '}' | ',')
        })
}

fn strip_yaml_node_properties(mut raw: &str) -> Option<(NodeProps, &str)> {
    let mut props = NodeProps::default();
    let mut saw_tag = false;
    loop {
        raw = raw.trim_start_matches([' ', '\t']);
        if let Some(after_amp) = raw.strip_prefix('&') {
            if props.anchor.is_some() {
                return None;
            }
            let end = after_amp.find([' ', '\t']).unwrap_or(after_amp.len());
            let anchor = &after_amp[..end];
            if !is_valid_anchor_name(anchor) {
                return None;
            }
            props.anchor = Some(anchor.to_owned());
            raw = &after_amp[end..];
            continue;
        }
        if raw.starts_with('!') {
            if saw_tag {
                return None;
            }
            let end = raw.find([' ', '\t']).unwrap_or(raw.len());
            let tag = &raw[..end];
            match tag {
                "!!str" | "!<tag:yaml.org,2002:str>" => {
                    saw_tag = true;
                    props.force_string = true;
                    raw = &raw[end..];
                    continue;
                }
                "!!null" | "!<tag:yaml.org,2002:null>" => {
                    saw_tag = true;
                    props.force_null = true;
                    raw = &raw[end..];
                    continue;
                }
                _ => return None,
            }
        }
        break;
    }
    Some((props, raw.trim_start_matches([' ', '\t'])))
}

fn split_top_level_key(line: &str) -> Option<(String, &str)> {
    if line.starts_with([' ', '\t']) {
        return None;
    }
    if line.starts_with('"') {
        let mut escaped = false;
        for (idx, ch) in line.char_indices().skip(1) {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                let k = parse_double_quoted_yaml(&line[..=idx])?;
                if k.is_empty() {
                    return None;
                }
                let rest = line[idx + 1..].trim_start_matches([' ', '\t']);
                let after_colon = rest.strip_prefix(':')?;
                return (after_colon.is_empty() || after_colon.starts_with([' ', '\t']))
                    .then_some((k, after_colon));
            }
        }
        return None;
    }
    if line.starts_with('\'') {
        let mut iter = line.char_indices().skip(1).peekable();
        while let Some((idx, ch)) = iter.next() {
            if ch == '\'' {
                if iter.peek().is_some_and(|&(_, next_ch)| next_ch == '\'') {
                    iter.next();
                    continue;
                }
                let k = parse_single_quoted_yaml(&line[..=idx])?;
                if k.is_empty() {
                    return None;
                }
                let rest = line[idx + 1..].trim_start_matches([' ', '\t']);
                let after_colon = rest.strip_prefix(':')?;
                return (after_colon.is_empty() || after_colon.starts_with([' ', '\t']))
                    .then_some((k, after_colon));
            }
        }
        return None;
    }
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' && (idx + 1 == bytes.len() || matches!(bytes[idx + 1], b' ' | b'\t')) {
            let k = line[..idx].trim_end_matches([' ', '\t']);
            if k.is_empty() {
                return None;
            }
            return Some((k.to_owned(), &line[idx + 1..]));
        }
    }
    None
}

fn strip_plain_yaml_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || matches!(bytes[idx - 1], b' ' | b'\t')) {
            return raw[..idx].trim_end_matches([' ', '\t']);
        }
    }
    raw.trim_end_matches([' ', '\t'])
}

fn is_block_scalar_header(raw: &str) -> bool {
    let Some(first) = raw.chars().next() else {
        return false;
    };
    if first != '>' && first != '|' {
        return false;
    }
    let mut chars = raw[first.len_utf8()..].chars().peekable();
    let mut saw_chomp = false;
    let mut saw_indent = false;
    while let Some(&ch) = chars.peek() {
        if !saw_chomp && (ch == '+' || ch == '-') {
            saw_chomp = true;
            chars.next();
        } else if !saw_indent && ch.is_ascii_digit() && ch != '0' {
            saw_indent = true;
            chars.next();
        } else {
            break;
        }
    }
    let rest: String = chars.collect();
    rest.is_empty()
        || (rest.starts_with([' ', '\t']) && rest.trim_start_matches([' ', '\t']).starts_with('#'))
}

fn parse_hex_escape(chars: &[char], idx: &mut usize, digits: usize) -> Option<char> {
    let end = idx.checked_add(digits)?;
    if end > chars.len() {
        return None;
    }
    let hex: String = chars[*idx..end].iter().collect();
    let code = u32::from_str_radix(&hex, 16).ok()?;
    let decoded = char::from_u32(code)?;
    *idx = end;
    Some(decoded)
}

fn parse_double_quoted_yaml(raw: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    if chars.first() != Some(&'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                let tail: String = chars[i + 1..].iter().collect();
                let tail = tail.trim_start_matches([' ', '\t']);
                return if tail.is_empty() || tail.starts_with('#') {
                    Some(out)
                } else {
                    None
                };
            }
            '\\' => {
                i += 1;
                let esc = *chars.get(i)?;
                i += 1;
                let decoded = match esc {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{0008}',
                    'f' => '\u{000C}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    'a' => '\u{0007}',
                    'v' => '\u{000B}',
                    'e' => '\u{001B}',
                    ' ' => ' ',
                    'N' => '\u{0085}',
                    '_' => '\u{00A0}',
                    'L' => '\u{2028}',
                    'P' => '\u{2029}',
                    'x' => parse_hex_escape(&chars, &mut i, 2)?,
                    'u' => parse_hex_escape(&chars, &mut i, 4)?,
                    'U' => parse_hex_escape(&chars, &mut i, 8)?,
                    other => other,
                };
                out.push(decoded);
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    None
}

fn parse_single_quoted_yaml(raw: &str) -> Option<String> {
    let chars: Vec<char> = raw.chars().collect();
    if chars.first() != Some(&'\'') {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i < chars.len() {
        if chars[i] == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            let tail: String = chars[i + 1..].iter().collect();
            let tail = tail.trim_start_matches([' ', '\t']);
            return if tail.is_empty() || tail.starts_with('#') {
                Some(out)
            } else {
                None
            };
        }
        out.push(chars[i]);
        i += 1;
    }
    None
}

fn finalize_scalar(value: String) -> FrontmatterField {
    let trimmed = value
        .chars()
        .take(4096)
        .collect::<String>()
        .trim()
        .to_owned();
    if trimmed.is_empty() {
        FrontmatterField::MissingOrNull
    } else {
        FrontmatterField::Scalar(trimmed)
    }
}

fn consume_indented_lines<'a, I>(lines: &mut std::iter::Peekable<I>)
where
    I: Iterator<Item = &'a str>,
{
    while let Some(&next) = lines.peek() {
        let line = next.trim_end_matches('\r');
        if line.trim() == "---" {
            break;
        }
        if line.starts_with([' ', '\t']) || line.trim().is_empty() {
            lines.next();
        } else {
            break;
        }
    }
}

fn collect_continuation_lines<'a, I>(
    mode: ContinuationMode,
    mut value: String,
    lines: &mut std::iter::Peekable<I>,
) -> Result<String, ()>
where
    I: Iterator<Item = &'a str>,
{
    while let Some(&next) = lines.peek() {
        let line = next.trim_end_matches('\r');
        if line.trim() == "---" {
            break;
        }
        if line.starts_with([' ', '\t']) || line.trim().is_empty() {
            lines.next();
            let trimmed = line.trim();
            if mode == ContinuationMode::Plain {
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if value.is_empty()
                    && (trimmed == "-" || trimmed.starts_with("- ") || trimmed.starts_with("-\t"))
                {
                    consume_indented_lines(lines);
                    return Err(());
                }
                let piece = strip_plain_yaml_comment(trimmed);
                if !piece.is_empty() {
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(piece);
                }
            } else {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(trimmed);
            }
            continue;
        }
        break;
    }
    Ok(value)
}

fn parse_entry_value<'a, I>(
    after_colon: &str,
    lines: &mut std::iter::Peekable<I>,
    anchors: &std::collections::HashMap<String, FrontmatterField>,
) -> (Option<String>, FrontmatterField)
where
    I: Iterator<Item = &'a str>,
{
    let raw = after_colon.trim();
    if raw.starts_with('*') {
        let cleaned = strip_plain_yaml_comment(raw);
        let alias = &cleaned[1..];
        consume_indented_lines(lines);
        let resolved = if is_valid_anchor_name(alias) {
            anchors
                .get(alias)
                .cloned()
                .unwrap_or(FrontmatterField::Invalid)
        } else {
            FrontmatterField::Invalid
        };
        return (None, resolved);
    }

    let Some((props, rest)) = strip_yaml_node_properties(raw) else {
        consume_indented_lines(lines);
        return (None, FrontmatterField::Invalid);
    };
    if props.force_null {
        consume_indented_lines(lines);
        let cleaned = strip_plain_yaml_comment(rest);
        let field = if matches!(cleaned, "" | "~" | "null" | "Null" | "NULL") {
            FrontmatterField::MissingOrNull
        } else {
            FrontmatterField::Invalid
        };
        return (props.anchor, field);
    }
    if rest.is_empty() || rest.starts_with('#') {
        let Ok(collected) =
            collect_continuation_lines(ContinuationMode::Plain, String::new(), lines)
        else {
            return (props.anchor, FrontmatterField::Invalid);
        };
        let field = if !props.force_string
            && matches!(collected.as_str(), "" | "~" | "null" | "Null" | "NULL")
        {
            FrontmatterField::MissingOrNull
        } else {
            finalize_scalar(collected)
        };
        return (props.anchor, field);
    }
    if is_block_scalar_header(rest) {
        let Ok(collected) =
            collect_continuation_lines(ContinuationMode::Block, String::new(), lines)
        else {
            return (props.anchor, FrontmatterField::Invalid);
        };
        return (props.anchor, finalize_scalar(collected));
    }
    if rest.starts_with('"') {
        consume_indented_lines(lines);
        let field =
            parse_double_quoted_yaml(rest).map_or(FrontmatterField::Invalid, finalize_scalar);
        return (props.anchor, field);
    }
    if rest.starts_with('\'') {
        consume_indented_lines(lines);
        let field =
            parse_single_quoted_yaml(rest).map_or(FrontmatterField::Invalid, finalize_scalar);
        return (props.anchor, field);
    }
    if rest.starts_with(['[', '{', '!', '&', '*', '>', '|']) {
        consume_indented_lines(lines);
        return (props.anchor, FrontmatterField::Invalid);
    }
    let initial = strip_plain_yaml_comment(rest).to_owned();
    let Ok(collected) = collect_continuation_lines(ContinuationMode::Plain, initial, lines) else {
        return (props.anchor, FrontmatterField::Invalid);
    };
    let field = if !props.force_string
        && matches!(collected.as_str(), "" | "~" | "null" | "Null" | "NULL")
    {
        FrontmatterField::MissingOrNull
    } else {
        finalize_scalar(collected)
    };
    (props.anchor, field)
}

// Only display scalar frontmatter fields. Never evaluate templates, YAML tags or body commands.
pub(crate) fn parse_field(document: &str, key: &str) -> FrontmatterField {
    let mut lines = document.trim_start_matches('\u{feff}').lines().peekable();
    if lines.next().map(str::trim) != Some("---") {
        return FrontmatterField::MissingOrNull;
    }
    let mut anchors = std::collections::HashMap::new();
    while let Some(raw_line) = lines.next() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim() == "---" {
            break;
        }
        let trimmed_start = line.trim_start_matches([' ', '\t']);
        if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
            continue;
        }
        if let Some((entry_key, after_colon)) = split_top_level_key(line) {
            let (anchor, parsed) = parse_entry_value(after_colon, &mut lines, &anchors);
            if entry_key == key {
                return parsed;
            }
            if let Some(anchor_name) = anchor
                && anchors.len() < 64
            {
                anchors.insert(anchor_name, parsed);
            }
        }
    }
    FrontmatterField::MissingOrNull
}

pub(crate) fn field(document: &str, key: &str) -> String {
    match parse_field(document, key) {
        FrontmatterField::Scalar(value) => value,
        FrontmatterField::MissingOrNull | FrontmatterField::Invalid => String::new(),
    }
}

pub(super) fn inspect_with_raw_name(
    directory: &Path,
    requested: &str,
) -> Result<Option<(SkillInfo, FrontmatterField)>> {
    inspect_with_raw_name_limit(directory, requested, FILE_LIMIT)
}

pub(super) fn inspect_with_raw_name_limit(
    directory: &Path,
    requested: &str,
    limit: u64,
) -> Result<Option<(SkillInfo, FrontmatterField)>> {
    let directory = match directory.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let entry = directory.join("SKILL.md");
    let target = match entry.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !target.starts_with(&directory) {
        bail!("Skill 说明文件超出目录范围");
    }
    let document = read(&target, limit)?;
    let raw_name = parse_field(&document, "name");
    let name = match &raw_name {
        FrontmatterField::Scalar(parsed) if !parsed.is_empty() => parsed.clone(),
        FrontmatterField::Scalar(_)
        | FrontmatterField::MissingOrNull
        | FrontmatterField::Invalid => requested.into(),
    };
    Ok(Some((
        SkillInfo {
            name,
            description: field(&document, "description"),
            directory: directory.to_str().context("Skill 路径不是 UTF-8")?.into(),
        },
        raw_name,
    )))
}

pub(super) fn inspect(directory: &Path, requested: &str) -> Result<Option<SkillInfo>> {
    Ok(inspect_with_raw_name(directory, requested)?.map(|(info, _)| info))
}

pub(crate) fn find_with_env(
    project: &Path,
    name: &str,
    environment: &latte_work_protocol::AgentEnvironment,
) -> Result<Option<SkillInfo>> {
    let config = crate::agent_environment::configured_variable("CLAUDE_CONFIG_DIR", environment)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            crate::agent_environment::configured_variable("HOME", environment)
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".claude"))
        })
        .context("无法确定 Agent 配置目录")?;
    find_in(project, &config, name)
}

pub(crate) fn find_in_roots(roots: &[PathBuf], name: &str) -> Result<Option<SkillInfo>> {
    if !crate::skills::component(name) {
        bail!("Skill 名称无效");
    }
    for root in roots {
        if let Some(found) = inspect(&root.join(name), name)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

pub(crate) fn scan_roots(roots: &[PathBuf]) -> Vec<(String, SkillInfo)> {
    const LIMIT: usize = 512;
    let mut seen_slugs = std::collections::HashSet::new();
    let mut seen_dirs = std::collections::HashSet::new();
    let mut found = Vec::new();
    for root in roots {
        let Ok(listing) = std::fs::read_dir(root) else {
            continue;
        };
        let mut entries: Vec<_> = listing.take(8192).filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            if found.len() >= LIMIT {
                return found;
            }
            let Some(slug) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !crate::skills::component(&slug) || seen_slugs.contains(&slug) {
                continue;
            }
            if let Ok(Some(info)) = inspect(&entry.path(), &slug)
                && seen_dirs.insert(info.directory.clone())
            {
                seen_slugs.insert(slug.clone());
                found.push((slug, info));
            }
        }
    }
    found
}

pub(crate) struct SkillClassifier {
    project: PathBuf,
    roots: Vec<PathBuf>,
    plugin_index_path: Option<PathBuf>,
    plugin_index: Option<Option<serde_json::Value>>,
    checked: usize,
}

impl SkillClassifier {
    const CLASSIFY_LIMIT: usize = 512;

    pub(crate) fn new(project: &Path, environment: &latte_work_protocol::AgentEnvironment) -> Self {
        let config =
            crate::agent_environment::configured_variable("CLAUDE_CONFIG_DIR", environment)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    crate::agent_environment::configured_variable("HOME", environment)
                        .filter(|v| !v.is_empty())
                        .map(|home| PathBuf::from(home).join(".claude"))
                });
        let mut roots = Vec::new();
        let plugin_index_path = config.as_ref().map(|cfg| {
            roots.push(cfg.join("skills"));
            cfg.join("plugins/installed_plugins.json")
        });
        for parent in project.ancestors().take(32) {
            roots.push(parent.join(".claude/skills"));
            if parent.join(".git").exists() {
                break;
            }
        }
        Self {
            project: project.to_path_buf(),
            roots,
            plugin_index_path,
            plugin_index: None,
            checked: 0,
        }
    }

    pub(crate) fn is_skill(&mut self, name: &str) -> bool {
        if self.plugin_index_path.is_none() || self.checked >= Self::CLASSIFY_LIMIT {
            return false;
        }
        let parts: Vec<_> = name.split(':').collect();
        if parts.len() > 2 || !parts.iter().all(|part| crate::skills::component(part)) {
            return false;
        }
        self.checked += 1;
        if parts.len() == 2 {
            let index = self.plugin_index.get_or_insert_with(|| {
                let path = self.plugin_index_path.as_ref()?;
                if !path.exists() {
                    return None;
                }
                let raw = read(path, 256 * 1024).ok()?;
                serde_json::from_str(&raw).ok()
            });
            let Some(index) = index.as_ref() else {
                return false;
            };
            return find_plugin_in_index(&self.project, index, parts[0], parts[1], name)
                .ok()
                .flatten()
                .is_some();
        }
        for root in &self.roots {
            if let Ok(Some(_)) = inspect(&root.join(name), name) {
                return true;
            }
        }
        false
    }
}

fn find_plugin_in_index(
    project: &Path,
    index: &serde_json::Value,
    plugin: &str,
    skill: &str,
    full_name: &str,
) -> Result<Option<SkillInfo>> {
    let mut matches = Vec::new();
    if let Some(plugins) = index.get("plugins").and_then(|p| p.as_object()) {
        for (key, installs) in plugins.iter().take(256) {
            if key.split('@').next() != Some(plugin) {
                continue;
            }
            for install in installs.as_array().into_iter().flatten().take(16) {
                if let Some(scope) = install.get("projectPath").and_then(|p| p.as_str())
                    && !project.starts_with(scope)
                {
                    continue;
                }
                if let Some(path) = install.get("installPath").and_then(|p| p.as_str()) {
                    let root = Path::new(path);
                    if !root.is_absolute() {
                        continue;
                    }
                    let info = inspect(&root.join("skills").join(skill), full_name)?;
                    let info = if info.is_some() {
                        info
                    } else {
                        inspect(root, full_name)?
                    };
                    if let Some(info) = info
                        && !matches
                            .iter()
                            .any(|existing: &SkillInfo| existing.directory == info.directory)
                    {
                        matches.push(info);
                    }
                }
            }
        }
    }
    if matches.len() > 1 {
        bail!("此 Skill 有多个安装位置，无法确认当前目录");
    }
    Ok(matches.pop())
}

pub(crate) fn find_in(project: &Path, config: &Path, name: &str) -> Result<Option<SkillInfo>> {
    let parts: Vec<_> = name.split(':').collect();
    if parts.len() > 2 || !parts.iter().all(|part| crate::skills::component(part)) {
        bail!("Skill 名称无效");
    }
    if parts.len() == 2 {
        // Resolve exact installed plugin identity, never scan arbitrary cached versions.
        let index = config.join("plugins/installed_plugins.json");
        if !index.exists() {
            return Ok(None);
        }
        let index: serde_json::Value = serde_json::from_str(&read(&index, 256 * 1024)?)?;
        return find_plugin_in_index(project, &index, parts[0], parts[1], name);
    }
    // Personal precedes project. Symlinked skill folders are supported by canonicalizing them.
    if let Some(info) = inspect(&config.join("skills").join(name), name)? {
        return Ok(Some(info));
    }
    for parent in project.ancestors().take(32) {
        if let Some(info) = inspect(&parent.join(".claude/skills").join(name), name)? {
            return Ok(Some(info));
        }
        if parent.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn skill(directory: &Path, contents: &str) {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), contents).unwrap();
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_home_absent_skill_metadata_keeps_project_and_user_lookups_and_overrides() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        for (relative, name) in [
            ("project/.claude/skills/claude-project", "Claude project"),
            (
                "project/.opencode/skills/opencode-project",
                "OpenCode project",
            ),
            ("profile/.claude/skills/claude-user", "Claude user"),
            (
                "profile/.config/opencode/skills/opencode-user",
                "OpenCode user",
            ),
            ("profile/.claude/skills/home-choice", "Wrong profile"),
            ("profile/.agents/skills/agent-home-choice", "Wrong profile"),
            ("explicit-home/.claude/skills/home-choice", "Explicit HOME"),
            (
                "explicit-home/.agents/skills/agent-home-choice",
                "Explicit HOME",
            ),
            (
                "claude-config/skills/config-choice",
                "Explicit Claude config",
            ),
            (
                "opencode-config/skills/config-choice",
                "Explicit OpenCode config",
            ),
        ] {
            skill(
                &root.path().join(relative),
                &format!("---\nname: {name}\n---\nBody"),
            );
        }
        for mode in ["native", "home", "config"] {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "agents::claude_skills::tests::windows_skill_metadata_fixture",
                    "--ignored",
                ])
                .env_remove("HOME")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("OPENCODE_CONFIG_DIR")
                .env_remove("XDG_CONFIG_HOME")
                .env("LATTE_TEST_SKILL_ROOT", root.path())
                .env("LATTE_TEST_SKILL_MODE", mode);
            if mode != "native" {
                command.env("HOME", root.path().join("explicit-home"));
            }
            if mode == "config" {
                command
                    .env("CLAUDE_CONFIG_DIR", root.path().join("claude-config"))
                    .env("OPENCODE_CONFIG_DIR", root.path().join("opencode-config"));
            }
            let (status, output) = latte_work_platform::process::output(
                &mut command,
                std::time::Duration::from_secs(15),
                16 * 1024,
            )
            .await
            .unwrap();
            assert!(status.success(), "{}", String::from_utf8_lossy(&output));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "isolated HOME/profile fixture launched by native skill regression"]
    async fn windows_skill_metadata_fixture() {
        let root = PathBuf::from(std::env::var_os("LATTE_TEST_SKILL_ROOT").unwrap());
        let project = root.join("project");
        let mode = std::env::var("LATTE_TEST_SKILL_MODE").unwrap();
        if mode == "native" {
            assert!(std::env::var_os("HOME").is_none());
            assert_eq!(
                crate::agent_environment::home_dir().unwrap(),
                latte_work_platform::dirs::home_dir().unwrap()
            );
        } else {
            assert_eq!(
                crate::agent_environment::home_dir().unwrap(),
                root.join("explicit-home")
            );
        }
        let expected = if mode == "config" {
            vec![
                ("claude", "config-choice", "Explicit Claude config"),
                ("opencode", "config-choice", "Explicit OpenCode config"),
                ("opencode", "agent-home-choice", "Explicit HOME"),
            ]
        } else if mode == "home" {
            vec![
                ("claude", "home-choice", "Explicit HOME"),
                ("opencode", "agent-home-choice", "Explicit HOME"),
            ]
        } else {
            assert!(std::env::var_os("HOME").is_none());
            vec![
                ("claude", "claude-project", "Claude project"),
                ("opencode", "opencode-project", "OpenCode project"),
                ("claude", "claude-user", "Claude user"),
                ("opencode", "opencode-user", "OpenCode user"),
            ]
        };
        for (agent, name, title) in expected {
            let mut environment = latte_work_protocol::AgentEnvironment::default();
            if mode == "native" && name.ends_with("-user") {
                environment.0.insert(
                    "HOME".into(),
                    root.join("profile").to_string_lossy().into_owned(),
                );
            }
            let found = crate::agents::skill_info(
                agent,
                project.clone(),
                name.into(),
                environment,
                None,
                None,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(found.name, title);
        }
    }

    #[test]
    fn dotted_names_match_the_manager_without_loosening_path_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config");
        let project = directory.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        skill(
            &config.join("skills/a.b"),
            "---\nname: Dot skill\n---\nBody",
        );
        assert_eq!(
            find_in(&project, &config, "a.b").unwrap().unwrap().name,
            "Dot skill"
        );
        for invalid in [
            ".hidden",
            "..",
            "../a.b",
            "a.b/../other",
            "a.b\\other",
            "plugin:.hidden",
        ] {
            assert!(find_in(&project, &config, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn reads_real_frontmatter_and_personal_precedence_without_running_body() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let project = temp.path().join("project");
        skill(
            &project.join(".claude/skills/review"),
            "---\nname: project\n---\n",
        );
        skill(
            &config.join("skills/review"),
            "---\nname: Review\ndescription: >-\n  Inspect changes\n  with evidence.\n---\n!`touch MUST_NOT_EXIST`\n",
        );
        let info = find_in(&project, &config, "review").unwrap().unwrap();
        assert_eq!(info.name, "Review");
        assert_eq!(info.description, "Inspect changes with evidence.");
        assert!(!temp.path().join("MUST_NOT_EXIST").exists());
        assert_eq!(
            field("---\ndescription: 'It''s read-only'\n---", "description"),
            "It's read-only"
        );
        assert_eq!(
            field("---\ndescription: \"Line\\nTwo\"\n---", "description"),
            "Line\nTwo"
        );
    }
    #[test]
    #[cfg(unix)]
    fn rejects_traversal_oversize_and_symlinked_entry_escape_but_accepts_skill_folder_links() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for name in ["../secret", "/tmp", "a:b:c", "a/skill", "."] {
            assert!(find_in(root, root, name).is_err());
        }
        skill(&root.join("actual"), "---\ndescription: linked\n---");
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::os::unix::fs::symlink(root.join("actual"), root.join("skills/linked")).unwrap();
        assert_eq!(
            find_in(root, root, "linked").unwrap().unwrap().description,
            "linked"
        );
        skill(
            &root.join("skills/large"),
            &"a".repeat(FILE_LIMIT as usize + 1),
        );
        assert!(find_in(root, root, "large").is_err());
        std::fs::create_dir_all(root.join("skills/escape")).unwrap();
        std::os::unix::fs::symlink(
            root.join("actual/SKILL.md"),
            root.join("skills/escape/SKILL.md"),
        )
        .unwrap();
        assert!(find_in(root, root, "escape").is_err());
        assert!(find_in(root, root, "missing").unwrap().is_none());
    }
    #[test]
    fn resolves_only_the_requested_installed_plugin() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let install = root.join("installed");
        skill(
            &install.join("skills/review"),
            "---\nname: Review\ndescription: Plugin review\n---",
        );
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::write(
            root.join("plugins/installed_plugins.json"),
            serde_json::json!({"plugins":{"example@market":[{"installPath":install}]}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            find_in(root, root, "example:review")
                .unwrap()
                .unwrap()
                .description,
            "Plugin review"
        );
        assert!(find_in(root, root, "other:review").unwrap().is_none());
    }

    #[test]
    fn sorts_before_truncating_large_roots_and_caches_plugin_index_once() {
        let temp = tempfile::tempdir().unwrap();
        let skills_root = temp.path().join("skills");
        for idx in 0..540 {
            skill(
                &skills_root.join(format!("zzz-skill-{idx:03}")),
                "---\nname: Late\n---",
            );
        }
        skill(&skills_root.join("aaa-first"), "---\nname: First\n---");
        let scanned = scan_roots(&[skills_root]);
        assert_eq!(scanned.len(), 512);
        assert_eq!(scanned[0].0, "aaa-first");

        let install = temp.path().join("installed");
        skill(&install.join("skills/review"), "---\nname: Review\n---");
        std::fs::create_dir_all(temp.path().join("plugins")).unwrap();
        let index_path = temp.path().join("plugins/installed_plugins.json");
        std::fs::write(
            &index_path,
            serde_json::json!({"plugins":{"example@market":[{"installPath":install}]}}).to_string(),
        )
        .unwrap();
        let env = latte_work_protocol::AgentEnvironment(std::collections::BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".into(),
            temp.path().to_string_lossy().into_owned(),
        )]));
        let mut classifier = SkillClassifier::new(temp.path(), &env);
        assert!(classifier.is_skill("example:review"));
        // Removing the file after the first lookup proves the parsed index is cached in memory.
        std::fs::remove_file(&index_path).unwrap();
        assert!(classifier.is_skill("example:review"));
        assert!(!classifier.is_skill("other:review"));
    }

    #[test]
    fn parses_yaml_comments_quotes_nulls_and_block_headers_accurately() {
        assert_eq!(
            parse_field("---\nname: real-skill # trailing comment\n---", "name"),
            FrontmatterField::Scalar("real-skill".into())
        );
        assert_eq!(
            parse_field("---\nname: real-tab\t# tab comment\n---", "name"),
            FrontmatterField::Scalar("real-tab".into())
        );
        assert_eq!(
            parse_field("---\nname: c#sharp-skill # trailing comment\n---", "name"),
            FrontmatterField::Scalar("c#sharp-skill".into())
        );
        assert_eq!(
            parse_field(
                "---\nname: \"quoted-skill\" # trailing comment\ndescription: \"desc#inside\" # comment\n---",
                "name"
            ),
            FrontmatterField::Scalar("quoted-skill".into())
        );
        assert_eq!(
            field(
                "---\ndescription: \"desc#inside\" # comment\n---",
                "description"
            ),
            "desc#inside"
        );
        assert_eq!(
            parse_field(
                "---\nname: 'single-skill' # trailing comment\ndescription: 'it''s # inside' # comment\n---",
                "name"
            ),
            FrontmatterField::Scalar("single-skill".into())
        );
        assert_eq!(
            field(
                "---\ndescription: 'it''s # inside' # comment\n---",
                "description"
            ),
            "it's # inside"
        );
        assert_eq!(
            parse_field(
                "---\nname: >-2 # header comment\n  folded-skill\ndescription: | # header comment\n  line one\n  # literal hash in block\n  line two\n---",
                "name"
            ),
            FrontmatterField::Scalar("folded-skill".into())
        );
        assert_eq!(
            field(
                "---\ndescription: | # header comment\n  line one\n  # literal hash in block\n  line two\n---",
                "description"
            ),
            "line one # literal hash in block line two"
        );
        assert_eq!(
            parse_field(
                "---\nname: # comment on key line\n  # full-line comment\n  multiline-plain # inline comment\n---",
                "name"
            ),
            FrontmatterField::Scalar("multiline-plain".into())
        );
        assert_eq!(
            parse_field("---\nname : spaced-colon # comment\n---", "name"),
            FrontmatterField::Scalar("spaced-colon".into())
        );
        for null_doc in [
            "---\nname: # empty with comment\n---",
            "---\nname: ~ # tilde null\n---",
            "---\nname: null # word null\n---",
            "---\nname: \"\" # empty quotes\n---",
        ] {
            assert_eq!(
                parse_field(null_doc, "name"),
                FrontmatterField::MissingOrNull,
                "{null_doc}"
            );
        }
        assert_eq!(
            parse_field("---\nname: \"null\" # quoted string null\n---", "name"),
            FrontmatterField::Scalar("null".into())
        );
        assert_eq!(
            parse_field("---\nname: &id001 anchored\n---", "name"),
            FrontmatterField::Scalar("anchored".into())
        );
        assert_eq!(
            parse_field(
                "---\ndefault_name: &id001 aliased-skill\nname: *id001 # alias comment\n---",
                "name"
            ),
            FrontmatterField::Scalar("aliased-skill".into())
        );
        assert_eq!(
            parse_field("---\nname: &id001 !!str tagged-anchored\n---", "name"),
            FrontmatterField::Scalar("tagged-anchored".into())
        );
        assert_eq!(
            parse_field("---\nname: first\n  second # continuation\n---", "name"),
            FrontmatterField::Scalar("first second".into())
        );
        assert_eq!(
            parse_field(
                "---\n\"name\": quoted-key\n'description': 'quoted-desc'\n---",
                "name"
            ),
            FrontmatterField::Scalar("quoted-key".into())
        );
        assert_eq!(
            field(
                "---\n\"name\": quoted-key\n'description': 'quoted-desc'\n---",
                "description"
            ),
            "quoted-desc"
        );
        for invalid_doc in [
            "---\nname: \"unclosed # comment\n---",
            "---\nname: 'unclosed # comment\n---",
            "---\nname: [a, b]\n---",
            "---\nname: \"extra\" trailing\n---",
            "---\nname: *missing_anchor\n---",
        ] {
            assert_eq!(
                parse_field(invalid_doc, "name"),
                FrontmatterField::Invalid,
                "{invalid_doc}"
            );
        }
    }
}
