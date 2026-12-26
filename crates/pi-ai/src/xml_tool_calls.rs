//! 正文 XML 工具调用恢复（移植自 `pi-xml-toolcall-audit` 的 fail-closed 补丁）。
//!
//! 上游 0.87.1 只认原生 `tool_calls`；部分 OpenAI 兼容模型会把调用写成正文
//! `<invoke name="..."><parameter ...>...</parameter></invoke>`，`finish_reason` 仍是
//! `stop`。这里只在“响应是 stop、没有原生 toolCall、且工具已声明”时恢复**完整**调用；
//! 代码块、未知工具、畸形参数、截断标签一律保持原文。

use serde_json::{Map, Value};

use crate::openai::ToolSpec;

/// 恢复结果：剩余正文 + 恢复出的工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveredXmlToolCalls {
    pub text: String,
    pub tool_calls: Vec<RecoveredToolCall>,
}

/// 一条恢复出的工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveredToolCall {
    pub name: String,
    pub arguments: Map<String, Value>,
}

/// 从正文里恢复完整的 XML 工具调用；不满足 fail-closed 条件时返回 `None`。
///
/// 移植 TS `utils/xml-tool-calls.ts`：`searchable` 是“把代码块替换成等长空白”的副本，
/// 只用于定位与匹配；取文本时用原文的同一区间，保证恢复出的参数不被掩盖。
#[must_use]
pub fn recover(text: &str, tools: &[ToolSpec]) -> Option<RecoveredXmlToolCalls> {
    let normalized = normalize_dsml(text);
    if !contains_invoke(&normalized) {
        return None;
    }
    let searchable = mask_code(&normalized);
    let ranges = find_invokes(&searchable, tools)?;
    if ranges.is_empty() {
        return None;
    }
    // `searchable` 与 `normalized` 等长（mask_code 只替换为空格），
    // 区间可以直接回落到 normalized 取正文；DSML 标记已在 normalized 中删除。
    let mut remaining = String::new();
    let mut cursor = 0;
    for range in &ranges {
        remaining.push_str(&normalized[cursor..range.start]);
        cursor = range.end;
    }
    remaining.push_str(&normalized[cursor..]);
    let tool_calls = ranges.iter().map(|range| range.call.clone()).collect();
    Some(RecoveredXmlToolCalls {
        text: remaining.trim().to_string(),
        tool_calls,
    })
}

struct InvokeRange {
    start: usize,
    end: usize,
    call: RecoveredToolCall,
}

fn contains_invoke(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<invoke") && lower.contains("</invoke")
}

/// 删除 `｜DSML｜` / `|DSML|` 标签标记。
///
/// 照 TS 正则 `([<>]\/?)([｜|]DSML[｜|])(?=\/?[a-z])`：只处理紧跟在 `<` 或 `</`
/// 之后、且后面是可选 `/` + 字母的标记；其他位置的文本不动。与 TS 一样，
/// 后续区间都在归一化后的文本上计算。
fn normalize_dsml(text: &str) -> String {
    const MARKERS: [&str; 2] = ["\u{FF5C}DSML\u{FF5C}", "|DSML|"];
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        if rest.starts_with('<') {
            let after_open = if rest.starts_with("</") { 2 } else { 1 };
            let marker_rest = &rest[after_open..];
            if let Some(marker) = MARKERS
                .iter()
                .find(|marker| marker_rest.starts_with(**marker))
            {
                let after_marker = &marker_rest[marker.len()..];
                let after_slash = after_marker.strip_prefix('/').unwrap_or(after_marker);
                if after_slash
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic())
                {
                    out.push_str(&rest[..after_open]);
                    index += after_open + marker.len();
                    continue;
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            index += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// 把 fenced / inline code 替换成等长空白，避免代码示例被当成可执行调用。
fn mask_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for (line_index, line) in text.split('\n').enumerate() {
        if line_index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        let fence_marker = fence_marker(trimmed);
        match (fence, fence_marker) {
            (None, Some((ch, len))) => {
                fence = Some((ch, len));
                out.push_str(&" ".repeat(line.len()));
            }
            (Some((open_ch, open_len)), Some((ch, len))) if ch == open_ch && len >= open_len => {
                fence = None;
                out.push_str(&" ".repeat(line.len()));
            }
            (Some(_), _) => out.push_str(&" ".repeat(line.chars().count())),
            (None, None) => out.push_str(&mask_inline_code(line)),
        }
    }
    out
}

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let len = line.chars().take_while(|ch| *ch == first).count();
    (len >= 3).then_some((first, len))
}

fn mask_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
            out.push_str(&" ".repeat(ch.len_utf8()));
        } else if in_code {
            out.push_str(&" ".repeat(ch.len_utf8()));
        } else {
            out.push(ch);
        }
    }
    out
}

fn find_invokes(searchable: &str, tools: &[ToolSpec]) -> Option<Vec<InvokeRange>> {
    let lower = searchable.to_ascii_lowercase();
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(open) = find_tag(&lower, cursor, "<invoke") {
        let tag_end = searchable[open..].find('>')? + open;
        let attributes = &searchable[open + "<invoke".len()..tag_end];
        let close = find_tag(&lower, tag_end, "</invoke")?;
        let close_end = searchable[close..].find('>')? + close;
        let name = attribute(attributes, "name")?;
        let tool = tools.iter().find(|tool| tool.name == name)?;
        let body = &searchable[tag_end + 1..close];
        let arguments = parse_parameters(body, tool)?;
        ranges.push(InvokeRange {
            start: open,
            end: close_end + 1,
            call: RecoveredToolCall { name, arguments },
        });
        cursor = close_end + 1;
    }
    // 开标签数量必须与成功解析的 invoke 数量一致，否则视为截断/畸形。
    if count_tag(&lower, "<invoke") != ranges.len() {
        return None;
    }
    Some(ranges)
}

/// 查找标签起点，要求标签名后不是标识符字符（避免把 `<invokes>` 当成 `<invoke>`）。
fn find_tag(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    let mut cursor = from;
    while let Some(offset) = find_from(haystack, cursor, needle) {
        let after = haystack.get(offset + needle.len()..)?;
        if after
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
        {
            return Some(offset);
        }
        cursor = offset + needle.len();
    }
    None
}

fn count_tag(haystack: &str, needle: &str) -> usize {
    let mut count = 0;
    let mut cursor = 0;
    while let Some(found) = find_tag(haystack, cursor, needle) {
        count += 1;
        cursor = found + needle.len();
    }
    count
}

fn find_from(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    haystack
        .get(from..)?
        .find(needle)
        .map(|offset| from + offset)
}

fn parse_parameters(body: &str, tool: &ToolSpec) -> Option<Map<String, Value>> {
    let lower = body.to_ascii_lowercase();
    let mut arguments = Map::new();
    let mut cursor = 0;
    let mut consumed = 0_usize;
    let mut parsed = 0_usize;
    while let Some(open) = find_tag(&lower, cursor, "<parameter") {
        if !body[consumed..open].trim().is_empty() {
            return None;
        }
        let tag_end = body[open..].find('>')? + open;
        let self_closing = body[..tag_end].trim_end().ends_with('/');
        let attributes = &body[open + "<parameter".len()..tag_end];
        let name = attribute(attributes, "name")?;
        parsed += 1;
        if self_closing {
            arguments.insert(name, Value::String(String::new()));
            consumed = tag_end + 1;
            cursor = tag_end + 1;
            continue;
        }
        let close = find_tag(&lower, tag_end + 1, "</parameter")?;
        let close_end = body[close..].find('>')? + close;
        let raw = &body[tag_end + 1..close];
        arguments.insert(name.clone(), parameter_value(raw, &name, tool)?);
        consumed = close_end + 1;
        cursor = close_end + 1;
    }
    if !body[consumed..].trim().is_empty() {
        return None;
    }
    // 开标签数与成功解析数必须一致（自闭合也计入）。
    if count_tag(&lower, "<parameter") != parsed {
        return None;
    }
    Some(arguments)
}

fn attribute(attributes: &str, name: &str) -> Option<String> {
    let lower = attributes.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find(name) {
        let start = cursor + offset;
        let before_ok = start == 0
            || !lower.as_bytes()[start - 1].is_ascii_alphanumeric()
                && lower.as_bytes()[start - 1] != b'_';
        let after = &lower[start + name.len()..];
        let after_trimmed = after.trim_start();
        if before_ok && after_trimmed.starts_with('=') {
            let rest = after_trimmed[1..].trim_start();
            let quote = rest.chars().next()?;
            if quote == '"' || quote == '\'' {
                let value_start = start
                    + name.len()
                    + (after.len() - after_trimmed.len())
                    + 1
                    + (rest.len() - rest[1..].len());
                let value_text = &attributes[value_start..];
                let end = value_text.find(quote)?;
                return Some(decode_entities(&value_text[..end]));
            }
        }
        cursor = start + name.len();
    }
    None
}

fn decode_entities(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parameter_value(raw: &str, name: &str, tool: &ToolSpec) -> Option<Value> {
    let value = decode_entities(raw);
    let trimmed = value.trim();
    let schema = tool
        .parameters
        .get("properties")
        .and_then(|properties| properties.get(name));
    let types = schema.map(schema_types).unwrap_or_default();
    if types.iter().any(|kind| kind == "string") {
        return Some(Value::String(value));
    }
    if types.iter().any(|kind| kind == "object" || kind == "array") {
        return serde_json::from_str::<Value>(trimmed).ok();
    }
    if types
        .iter()
        .any(|kind| matches!(kind.as_str(), "number" | "integer" | "boolean" | "null"))
    {
        if matches!(trimmed, "true" | "false" | "null") {
            return serde_json::from_str::<Value>(trimmed).ok();
        }
        if let Ok(Value::Number(number)) = serde_json::from_str::<Value>(trimmed) {
            if number.as_f64().is_some_and(f64::is_finite) {
                return Some(Value::Number(number));
            }
        }
    }
    Some(Value::String(value))
}

fn schema_types(schema: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(kind) = schema.get("type") {
        match kind {
            Value::String(kind) => out.push(kind.clone()),
            Value::Array(kinds) => {
                out.extend(kinds.iter().filter_map(Value::as_str).map(str::to_string))
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => {}
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(items) = schema.get(key).and_then(Value::as_array) {
            for item in items {
                out.extend(schema_types(item));
            }
        }
    }
    out
}
