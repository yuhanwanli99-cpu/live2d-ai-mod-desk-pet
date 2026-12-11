//! 简易会话框的跨平台历史：与气泡省略策略完全分离，最多保留 64 条。

use std::collections::VecDeque;

pub const MAX_LINES: usize = 64;
/// 仅防止异常输入无限占内存；普通长句（包括数千字）逐字保留。
pub const MAX_ENTRY_CHARS: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    id: u64,
    who: &'static str,
    text: String,
    stream: Option<(u64, u64, bool)>,
}

#[derive(Debug, Default)]
pub struct History {
    lines: VecDeque<Line>,
    next_id: u64,
}

impl History {
    pub const fn new() -> Self {
        Self {
            lines: VecDeque::new(),
            next_id: 0,
        }
    }

    pub fn push(&mut self, who: &'static str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let mut chars = text.chars();
        let mut owned = String::new();
        if chars.by_ref().take(MAX_ENTRY_CHARS + 1).count() > MAX_ENTRY_CHARS {
            owned.extend(text.chars().take(MAX_ENTRY_CHARS));
            owned.push('…');
        }
        self.next_id += 1;
        self.lines.push_back(Line {
            id: self.next_id,
            who,
            stream: None,
            text: if owned.is_empty() {
                text.to_string()
            } else {
                owned
            },
        });
        while self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
    }

    pub fn reply_progress(&mut self, message: u64, revision: u64, ended: bool, text: &str) -> bool {
        let text: String = text.chars().take(MAX_ENTRY_CHARS).collect();
        if let Some(line) = self
            .lines
            .iter_mut()
            .find(|line| line.stream.is_some_and(|(id, _, _)| id == message))
        {
            let (_, current, done) = line.stream.unwrap();
            if done || revision <= current {
                return false;
            }
            line.text = text;
            line.stream = Some((message, revision, ended));
            return true;
        }
        if text.is_empty() {
            return false;
        }
        self.push("AI", &text);
        if let Some(line) = self.lines.back_mut() {
            line.stream = Some((message, revision, ended));
        }
        true
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn saved(&self) -> Vec<(String, String)> {
        self.lines
            .iter()
            .filter(|line| line.stream.is_none_or(|(_, _, ended)| ended))
            .map(|line| (line.who.to_string(), line.text.clone()))
            .collect()
    }

    pub fn items(&self) -> impl Iterator<Item = (u64, String)> + '_ {
        self.lines
            .iter()
            .map(|line| (line.id, format!("{}：{}", line.who, line.text)))
    }

    /// Win32 多行 EDIT 使用 CRLF；存储中的每条正文不被气泡截断。
    #[must_use]
    pub fn rendered_text(&self) -> String {
        if self.lines.is_empty() {
            return "（还没有对话）".to_string();
        }
        self.items()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join("\r\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_progress_ignores_replays_and_keeps_stable_display_id() {
        let mut h = History::new();
        assert!(h.reply_progress(16, 2, false, "你"));
        let id = h.items().next().unwrap().0;
        assert!(!h.reply_progress(16, 1, false, "旧"));
        assert!(h.reply_progress(16, 3, true, "你好"));
        assert!(!h.reply_progress(16, 4, true, "晚到"));
        assert_eq!(h.items().collect::<Vec<_>>(), vec![(id, "AI：你好".into())]);
    }

    #[test]
    fn history_keeps_complete_long_sentences_not_bubble_truncation() {
        let mut history = History::default();
        let long = format!("开头{}结尾", "完整长句".repeat(1000));
        history.push("AI", &long);
        assert_eq!(history.rendered_text(), format!("AI：{long}"));
        assert!(long.chars().count() > super::super::bubble::MAX_CHARS);
    }

    #[test]
    fn history_keeps_only_the_bounded_tail() {
        let mut history = History::default();
        history.push("我", "  \n ");
        assert_eq!(history.rendered_text(), "（还没有对话）");
        for index in 0..MAX_LINES + 5 {
            history.push("我", &format!("第 {index} 句"));
        }
        let rendered = history.rendered_text();
        assert_eq!(rendered.lines().count(), MAX_LINES);
        assert!(!rendered.contains("第 0 句"));
        assert!(!rendered.contains("第 4 句"));
        assert!(rendered.contains("第 5 句"));
        assert!(rendered.contains(&format!("第 {} 句", MAX_LINES + 4)));
    }

    #[test]
    fn only_the_large_safety_limit_can_clip_an_entry() {
        let mut history = History::default();
        history.push("AI", &"安".repeat(MAX_ENTRY_CHARS + 10));
        let rendered = history.rendered_text();
        assert_eq!(rendered.chars().count(), 3 + MAX_ENTRY_CHARS + 1);
        assert!(rendered.ends_with('…'));
    }
}
