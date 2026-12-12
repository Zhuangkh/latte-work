//! ACP tool snapshots omit unchanged fields. Keep complete arguments until the turn ends.
use serde_json::{Value, json};

const LIMIT: usize = 4096;
const COMMAND_KEYS: &[&str] = &["command", "cmd", "commandLine", "CommandLine"];
const PATH_KEYS: &[&str] = &[
    "path",
    "file_path",
    "filePath",
    "absolutePath",
    "AbsolutePath",
    "TargetFile",
    "directory",
];

#[derive(Clone, Default, PartialEq)]
pub(super) struct Operation {
    title: Option<String>,
    kind: Option<String>,
    raw: Option<Value>,
    locations: Option<Value>,
    diff: Option<Value>,
}

fn bounded(value: &Value) -> Value {
    if serde_json::to_vec(value).is_ok_and(|data| data.len() <= LIMIT) {
        value.clone()
    } else {
        Value::Null
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

impl Operation {
    pub(super) fn merge(&mut self, snapshot: &Value) {
        let identified = self.title().is_some();
        for (key, slot) in [("title", &mut self.title), ("kind", &mut self.kind)] {
            if let Some(value) = snapshot.get(key) {
                let new = text(value).filter(|s| s.len() <= 512).map(str::to_owned);
                if new.is_none() || (identified && *slot != new) {
                    self.raw = None;
                    self.locations = None;
                    self.diff = None;
                }
                *slot = new;
            }
        }
        if let Some(raw) = snapshot.get("rawInput") {
            // A new argument snapshot supersedes supplemental details from the previous operation.
            if self.raw.as_ref().is_some_and(|previous| previous != raw) {
                self.locations = None;
                self.diff = None;
            }
            self.raw = Some(bounded(raw));
        }
        if let Some(locations) = snapshot.get("locations") {
            self.locations = Some(bounded(locations));
        }
        if let Some(items) = snapshot["content"].as_array()
            && items.iter().any(|item| item["type"] == "diff")
        {
            self.diff = Some(bounded(&snapshot["content"]));
        }
    }

    pub(super) fn title(&self) -> Option<&str> {
        self.title.as_deref().or(self.kind.as_deref())
    }

    pub(super) fn approval_input(&self) -> Option<Value> {
        let title = self.title()?.to_ascii_lowercase();
        let kind = self.kind.as_deref().unwrap_or("");
        let shell = kind == "execute"
            || title == "run"
            || ["bash", "shell", "terminal", "command", "execute"]
                .iter()
                .any(|word| title.contains(word));
        let file = matches!(kind, "read" | "edit" | "delete" | "move" | "search")
            || [
                "read", "write", "edit", "delete", "move", "file", "list", "search",
            ]
            .iter()
            .any(|word| title.contains(word));
        let mut input = self.raw.clone().unwrap_or_else(|| json!({}));
        if let Some(raw) = text(&input) {
            input = match (shell, file) {
                (true, _) => json!({"command":raw}),
                (false, true) => json!({"path":raw}),
                _ => return None,
            };
        }
        let fields = input.as_object()?;
        let mut commands = COMMAND_KEYS.iter().filter_map(|key| fields.get(*key));
        if let Some(first) = commands.next() {
            let command = text(first)?;
            if (!shell && file) || commands.any(|value| text(value) != Some(command)) {
                return None;
            }
            input["command"] = Value::String(command.to_owned());
        } else {
            if shell || !file {
                return None;
            }
            let mut paths = PATH_KEYS
                .iter()
                .filter_map(|key| fields.get(*key))
                .peekable();
            let named_target = paths.peek().is_some();
            let located = self
                .locations
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|paths| !paths.is_empty());
            if paths.any(|value| text(value).is_none())
                || (!named_target && !located && self.diff.is_none())
            {
                return None;
            }
        }
        if let Some(locations) = &self.locations {
            let paths = locations.as_array()?;
            if !paths.iter().all(|item| text(&item["path"]).is_some()) {
                return None;
            }
            if !paths.is_empty() {
                if input
                    .get("locations")
                    .is_some_and(|value| value != locations)
                {
                    return None;
                }
                input["locations"] = locations.clone();
            }
        }
        if let Some(diff) = &self.diff {
            let items = diff.as_array()?;
            if !items
                .iter()
                .filter(|item| item["type"] == "diff")
                .all(|item| text(&item["path"]).is_some())
            {
                return None;
            }
            if input.get("content").is_some_and(|value| value != diff) {
                return None;
            }
            input["content"] = diff.clone();
        }
        (input.as_object().is_some_and(|fields| !fields.is_empty())
            && serde_json::to_vec(&input).ok()?.len() <= LIMIT)
            .then_some(input)
    }
}
