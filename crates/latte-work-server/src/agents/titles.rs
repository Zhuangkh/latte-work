//! Bounded, visible conversation context for optional title generation.
const PROMPT_CHARS: usize = 2048;
const REPLY_CHARS: usize = 4096;

#[derive(Default)]
pub(super) struct Context {
    prompt: String,
    reply: String,
}

impl Context {
    #[cfg(test)]
    pub(super) fn new(prompt: &str) -> Self {
        Self::with_mode(prompt, false)
    }

    pub(super) fn with_mode(prompt: &str, side_chat: bool) -> Self {
        Self {
            prompt: clean_prompt(prompt, side_chat),
            reply: String::new(),
        }
    }

    pub(super) fn reply(&mut self, text: &str) {
        // Retain the latest visible prose, including the delivered result rather
        // than filling the budget with the initial acknowledgement.
        let tail: Vec<_> = text.chars().rev().take(REPLY_CHARS).collect();
        self.reply.extend(tail.into_iter().rev());
        let excess = self.reply.chars().count().saturating_sub(REPLY_CHARS);
        if excess > 0 {
            let offset = self.reply.char_indices().nth(excess).map_or(0, |(i, _)| i);
            self.reply.drain(..offset);
        }
    }

    pub(super) fn description(&self) -> String {
        format!("{}\n\nAssistant reply:\n{}", self.prompt, self.reply)
    }
}

fn clean_prompt(prompt: &str, side_chat: bool) -> String {
    let visible = crate::predictions::visible_prompt(prompt).trim();
    if !side_chat {
        let base = if visible.is_empty() { prompt } else { visible };
        return base.chars().take(PROMPT_CHARS).collect();
    }
    let non_quote: Vec<&str> = visible
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect();
    let joined = non_quote.join("\n");
    let trimmed = joined.trim();
    let chosen = if !trimmed.is_empty() {
        trimmed
    } else if !visible.is_empty() {
        visible
    } else {
        prompt.trim()
    };
    chosen.chars().take(PROMPT_CHARS).collect()
}

pub(super) fn valid(title: &str) -> Option<&str> {
    let title = title.trim();
    (!title.is_empty() && title.chars().count() <= 100 && !title.chars().any(char::is_control))
        .then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_context_keeps_the_request_and_latest_visible_reply() {
        let mut context = Context::new(&"中🙂".repeat(2000));
        context.reply(&"旧".repeat(5000));
        context.reply("完成：修复拖入附件失败");
        assert_eq!(context.prompt.chars().count(), PROMPT_CHARS);
        assert_eq!(context.reply.chars().count(), REPLY_CHARS);
        assert!(context.description().ends_with("完成：修复拖入附件失败"));
        assert!(valid("  修复附件拖入  ").is_some());
        for invalid in ["", "a\nb", &"中".repeat(101)] {
            assert!(valid(invalid).is_none());
        }
    }

    #[test]
    fn side_chat_context_strips_parent_quotes_and_trailing_manifests() {
        let prompt = "> 主会话里的旧结论\n> 第二行引用\n\n排查侧聊重连超时\n\n会话注释（所选原文与用户评论）：\n{\"version\":1,\"entries\":[]}\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n[{\"path\":\"src/lib.rs\",\"type\":\"file\"}]";
        let mut side = Context::with_mode(prompt, true);
        side.reply("已定位为超时阈值过短");
        assert_eq!(
            side.description(),
            "排查侧聊重连超时\n\nAssistant reply:\n已定位为超时阈值过短"
        );

        let quote_only = "> 仅引用这一段解释原因";
        let fallback = Context::with_mode(quote_only, true);
        assert_eq!(fallback.prompt, "> 仅引用这一段解释原因");
    }
}
