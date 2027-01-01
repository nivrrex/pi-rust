//! 分支摘要的条目准备与提示词构造（ref `coding-agent/src/core/compaction/branch-summarization.ts`）。
//!
//! 与上游 v1.11 回移保持一致：最新的 `context_edit` 会作用于被摘要条目（隐藏或替换内容），
//! 输出上限由模型 `maxTokens` 决定（见 `compaction::summarization_max_tokens`）。

use std::collections::HashMap;

use serde_json::Value;

use crate::agent::compaction::{
    compute_file_lists, create_file_ops, estimate_tokens, extract_file_ops_from_message,
    format_file_operations, serialize_conversation, session_entry_to_context_messages,
    CompactionError, FileOperations,
};
use crate::agent::compaction_prompts::{BRANCH_SUMMARY_PREAMBLE, BRANCH_SUMMARY_PROMPT};
use crate::agent::projection::project_session_entry_with_edit;
use crate::session::SessionEntry;
use pi_ai::message::Message;

/// `prepareBranchEntries` 的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct BranchPreparation {
    pub messages: Vec<Message>,
    pub file_ops: FileOperations,
    pub total_tokens: u64,
}

/// 分支摘要请求所需的提示词与文件清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchSummaryPrompt {
    /// `None` 表示分支没有可摘要内容（上游直接返回 `"No content to summarize"`）。
    pub prompt_text: Option<String>,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

fn entry_message(
    entry: &SessionEntry,
    edit: Option<&SessionEntry>,
) -> Result<Option<Message>, CompactionError> {
    match entry {
        SessionEntry::Message { message, .. } => {
            if matches!(message, Message::ToolResult { .. }) {
                return Ok(None);
            }
            if edit.is_some() {
                Ok(project_session_entry_with_edit(entry, edit)?
                    .into_iter()
                    .next())
            } else {
                Ok(Some(message.clone()))
            }
        }
        SessionEntry::CustomMessage { .. } => {
            if edit.is_some() {
                Ok(project_session_entry_with_edit(entry, edit)?
                    .into_iter()
                    .next())
            } else {
                Ok(session_entry_to_context_messages(entry)?.into_iter().next())
            }
        }
        SessionEntry::BranchSummary { .. } => Ok(session_entry_to_context_messages(entry)?
            .into_iter()
            .find(|message| matches!(message, Message::BranchSummary { .. }))),
        SessionEntry::Compaction {
            summary,
            tokens_before,
            timestamp,
            ..
        } => Ok(Some(Message::CompactionSummary {
            summary: summary.clone(),
            tokens_before: *tokens_before,
            timestamp: crate::timefmt::iso8601_to_unix_millis(timestamp).unwrap_or(0),
            extra: serde_json::Map::new(),
        })),
        SessionEntry::ThinkingLevelChange { .. }
        | SessionEntry::ModelChange { .. }
        | SessionEntry::ContextEdit { .. } => Ok(None),
        SessionEntry::Unknown(_not_known) => Ok(None),
    }
}

/// ref `branch-summarization.ts:203-249` `prepareBranchEntries`。
///
/// `token_budget == 0` 表示不限制；从新到旧累加直到超出预算，summary 类条目在剩余空间
/// 足够（<90% 已用）时仍尽量保留。
pub fn prepare_branch_entries(
    entries: &[SessionEntry],
    token_budget: u64,
) -> Result<BranchPreparation, CompactionError> {
    let mut file_ops = create_file_ops();
    for entry in entries {
        if let SessionEntry::BranchSummary { extra, .. } = entry {
            let from_hook = extra
                .get("fromHook")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !from_hook {
                if let Some(details) = extra.get("details") {
                    if let Some(read) = details.get("readFiles").and_then(Value::as_array) {
                        for path in read.iter().filter_map(Value::as_str) {
                            file_ops.read.insert(path.to_string());
                        }
                    }
                    if let Some(modified) = details.get("modifiedFiles").and_then(Value::as_array) {
                        for path in modified.iter().filter_map(Value::as_str) {
                            file_ops.edited.insert(path.to_string());
                        }
                    }
                }
            }
        }
    }

    // 最新 context_edit 按 targetId 生效（后出现覆盖先出现）。
    let mut edits: HashMap<&str, &SessionEntry> = HashMap::new();
    for entry in entries {
        if let SessionEntry::ContextEdit { target_id, .. } = entry {
            edits.insert(target_id.as_str(), entry);
        }
    }

    let mut messages: Vec<Message> = Vec::new();
    let mut total_tokens: u64 = 0;
    for entry in entries.iter().rev() {
        let edit = entry.id().and_then(|id| edits.get(id).copied());
        let Some(message) = entry_message(entry, edit)? else {
            continue;
        };
        extract_file_ops_from_message(&message, &mut file_ops);
        let tokens = estimate_tokens(&message);
        if token_budget > 0 && total_tokens.saturating_add(tokens) > token_budget {
            if matches!(
                entry,
                SessionEntry::Compaction { .. } | SessionEntry::BranchSummary { .. }
            ) && total_tokens < token_budget.saturating_mul(9) / 10
            {
                messages.insert(0, message);
                total_tokens = total_tokens.saturating_add(tokens);
            }
            break;
        }
        messages.insert(0, message);
        total_tokens = total_tokens.saturating_add(tokens);
    }
    Ok(BranchPreparation {
        messages,
        file_ops,
        total_tokens,
    })
}

/// 构造分支摘要模型的 user 文本（ref `branch-summarization.ts:321-335`）。
pub fn build_branch_summary_prompt(
    entries: &[SessionEntry],
    token_budget: u64,
    custom_instructions: Option<&str>,
    replace_instructions: bool,
) -> Result<BranchSummaryPrompt, CompactionError> {
    let preparation = prepare_branch_entries(entries, token_budget)?;
    let (read_files, modified_files) = compute_file_lists(&preparation.file_ops);
    let prompt_text = if preparation.messages.is_empty() {
        None
    } else {
        let llm_messages = pi_ai::message::to_llm_messages(&preparation.messages);
        let conversation_text = serialize_conversation(&llm_messages);
        let instructions = if replace_instructions {
            custom_instructions.unwrap_or("").to_string()
        } else if let Some(custom) = custom_instructions {
            format!("{BRANCH_SUMMARY_PROMPT}\n\nAdditional focus: {custom}")
        } else {
            BRANCH_SUMMARY_PROMPT.to_string()
        };
        Some(format!(
            "<conversation>\n{conversation_text}\n</conversation>\n\n{instructions}"
        ))
    };
    Ok(BranchSummaryPrompt {
        prompt_text,
        read_files,
        modified_files,
    })
}

/// 分支摘要最终落盘文本（preamble + 模型输出 + 文件操作清单）。
#[must_use]
pub fn format_branch_summary(
    body: &str,
    read_files: &[String],
    modified_files: &[String],
) -> String {
    let mut summary = format!("{BRANCH_SUMMARY_PREAMBLE}{body}");
    summary.push_str(&format_file_operations(read_files, modified_files));
    summary
}
