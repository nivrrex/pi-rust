#!/usr/bin/env bash
# scripts/lint-banned.sh —— AGENTS.md「代码约束」里的禁止项检查。
#
# 检查范围：crates/*/src/**/*.rs 中的**非测试代码**（`#[cfg(test)]` 模块与 tests/ 目录被剔除）。
# 检查项：
#   1. unsafe（各 crate 由 workspace lints `unsafe_code = "deny"` 兜底，这里做全仓文本级检查）
#   2. 非测试代码中的 unwrap() / expect() / panic!() / todo!() / unimplemented!()
#   3. 非测试代码中的 match 通配分支 `_ =>`
#   4. 源码中的 `#![deny(warnings)]`（警告即错误由 clippy `-D warnings` / CI 承担）
#   5. 逐行抑制标记（必须写在同一行的注释里）：
#      `// lint-banned: allow-wildcard`、`// lint-banned: allow-unsafe`。
#      `allow-unsafe` 只用于本仓**唯一**一处 SIGPIPE 复位（`crates/pi-cli/src/main.rs`），
#      该处另有 `#[expect(unsafe_code, reason = "...")]` 与 `// SAFETY:` 注释。
#      AGENTS.md 只禁止对核心枚举用 `_ =>`，本脚本按"一律禁止"实现以获得静态保证；
#      确需对非核心枚举做通配时，在该行加 `// lint-banned: allow-wildcard` 抑制。
#
# 用法：
#   scripts/lint-banned.sh            # 检查全仓
#   scripts/lint-banned.sh --self-test  # 用故意违规的样例证明本脚本能报错

set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

PY="${PYTHON:-python3}"

read -r -d '' SCANNER <<'PYEOF'
import re
import sys
from pathlib import Path

RULES = [
    ("unsafe", re.compile(r"\bunsafe\b")),
    ("unwrap", re.compile(r"\.unwrap\s*\(\s*\)")),
    ("expect", re.compile(r"\.expect\s*\(")),
    ("panic", re.compile(r"\bpanic!\s*\(")),
    ("todo", re.compile(r"\btodo!\s*\(")),
    ("unimplemented", re.compile(r"\bunimplemented!\s*\(")),
    ("wildcard", re.compile(r"(?<![A-Za-z0-9_])_\s*(?:=>|if\b)")),
    ("deny-warnings", re.compile(r"#!\s*\[\s*deny\s*\(\s*warnings\s*\)\s*\]")),
]

ALLOW = "// lint-banned: allow-wildcard"
ALLOW_UNSAFE = "// lint-banned: allow-unsafe"
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")


def preserve_newlines(mask: list[str], text: str, start: int, end: int) -> None:
    mask[start:end] = ["\n" if ch == "\n" else " " for ch in text[start:end]]


def raw_string_end(text: str, start: int) -> int | None:
    n = len(text)
    i = start
    if i < n and text[i] == "b":
        i += 1
    if i >= n or text[i] != "r":
        return None
    i += 1
    hashes = 0
    while i < n and text[i] == "#":
        hashes += 1
        i += 1
    if i >= n or text[i] != '"':
        return None
    closing = '"' + "#" * hashes
    end = text.find(closing, i + 1)
    return len(text) if end < 0 else end + len(closing)


def quoted_string_end(text: str, quote_index: int) -> int:
    i = quote_index + 1
    n = len(text)
    while i < n:
        if text[i] == "\\":
            i = min(n, i + 2)
            continue
        if text[i] == '"':
            return i + 1
        i += 1
    return n


def char_or_lifetime_end(text: str, pos: int) -> int | None:
    """Return end of a char literal/lifetime token at `'`, else None."""
    n = len(text)
    if pos + 1 >= n or text[pos] == "\n":
        return None
    if text[pos + 1] == "\\":
        i = pos + 2
        while i < n:
            if text[i] == "\\":
                i += 2
                continue
            if text[i] == "'":
                return i + 1
            if text[i] == "\n":
                break
            i += 1
        return pos + 1
    if pos + 2 < n and text[pos + 2] == "'" and text[pos + 1] != "\n":
        return pos + 3
    # Lifetime or label (`'a`, `'static`, `'loop:`): blank token too so names do not trip keyword rules.
    if text[pos + 1].isalpha() or text[pos + 1] == "_":
        i = pos + 2
        while i < n and (text[i].isalnum() or text[i] == "_"):
            i += 1
        return i
    return None


def scrub_rust(text: str) -> str:
    """Blank comments, strings, char literals and lifetimes; preserve offsets/newlines/allow markers."""
    n = len(text)
    mask = list(text)
    i = 0
    while i < n:
        ch = text[i]
        if text.startswith("//", i):
            end = text.find("\n", i)
            if end < 0:
                end = n
            preserve_newlines(mask, text, i, end)
            segment = text[i:end]
            for marker in (ALLOW, ALLOW_UNSAFE):
                pos = segment.find(marker)
                if pos >= 0:
                    mstart = i + pos
                    mask[mstart : mstart + len(marker)] = marker
            i = end
            continue
        if text.startswith("/*", i):
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            preserve_newlines(mask, text, i, j)
            segment = text[i:j]
            for marker in (ALLOW, ALLOW_UNSAFE):
                start = 0
                while True:
                    pos = segment.find(marker, start)
                    if pos < 0:
                        break
                    mstart = i + pos
                    mask[mstart : mstart + len(marker)] = marker
                    start = pos + len(marker)
            i = j
            continue
        raw_end = raw_string_end(text, i)
        if raw_end is not None:
            preserve_newlines(mask, text, i, raw_end)
            i = raw_end
            continue
        if ch == '"':
            end = quoted_string_end(text, i)
            preserve_newlines(mask, text, i, end)
            i = end
            continue
        if ch == "'":
            end = char_or_lifetime_end(text, i)
            if end is not None:
                preserve_newlines(mask, text, i, end)
                i = end
                continue
        i += 1
    return "".join(mask)


def strip_cfg_test(text: str) -> str:
    """Blank `#[cfg(test)]` items (brace block or `;`) while preserving line numbers."""
    scrubbed = scrub_rust(text)
    mask = list(scrubbed)
    n = len(scrubbed)
    search_from = 0
    while True:
        match = CFG_TEST_RE.search(scrubbed, search_from)
        if not match:
            break
        start = match.start()
        i = match.end()
        depth = 0
        while i < n:
            ch = scrubbed[i]
            if ch in "([":
                depth += 1
            elif ch in ")]":
                depth = max(0, depth - 1)
            elif depth == 0 and ch == ";":
                preserve_newlines(mask, scrubbed, start, i + 1)
                search_from = i + 1
                break
            elif depth == 0 and ch == "{":
                braces = 1
                j = i + 1
                while j < n and braces:
                    if scrubbed[j] == "{":
                        braces += 1
                    elif scrubbed[j] == "}":
                        braces -= 1
                    j += 1
                preserve_newlines(mask, scrubbed, start, j)
                search_from = j
                break
            i += 1
        else:
            break
    return "".join(mask)


def scan_text(raw: str, strip_tests: bool = True) -> list[str]:
    stripped = strip_cfg_test(raw).splitlines() if strip_tests else scrub_rust(raw).splitlines()
    findings: list[str] = []
    for index, (lineno, line) in enumerate(enumerate(stripped, start=1)):
        previous = stripped[index - 1] if index > 0 else ""
        for name, pattern in RULES:
            if not pattern.search(line):
                continue
            if name == "wildcard" and (ALLOW in line or ALLOW in previous):
                continue
            if name == "unsafe" and (ALLOW_UNSAFE in line or ALLOW_UNSAFE in previous):
                continue
            if name == "panic" and "#[should_panic]" in line:
                continue
            findings.append(f"{lineno}: 禁止项 {name}: {line.strip()[:100]}")
    return findings


def scan(paths: list[Path]) -> list[str]:
    findings: list[str] = []
    for path in paths:
        raw = path.read_text(encoding="utf-8")
        is_test_path = "tests/" in path.as_posix()
        for finding in scan_text(raw, strip_tests=not is_test_path):
            findings.append(f"{path}:{finding}")
    return findings


if __name__ == "__main__":
    args = sys.argv[1:]
    if args and args[0] == "--scan":
        findings = scan([Path(a) for a in args[1:]])
        for f in findings:
            print(f)
        sys.exit(1 if findings else 0)
    print("scanner: usage --scan <files>", file=sys.stderr)
    sys.exit(2)
PYEOF

scan_files() {
    find crates -type f -name '*.rs' -path '*/src/*' ! -path '*/tests/*' | sort
}

self_test() {
    local tmp findings
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' RETURN

    cat >"$tmp/unsafe.rs" <<'EOF'
pub fn f() { let x = 1; let _p = unsafe { &x }; }
EOF
    cat >"$tmp/unsafe_allowed.rs" <<'EOF'
pub fn f() { let x = 1; let _p = unsafe { &x }; // lint-banned: allow-unsafe
}
EOF
    cat >"$tmp/unwrap.rs" <<'EOF'
pub fn f() -> i32 { let v: Vec<i32> = Vec::new(); v[0].unwrap() }
EOF
    cat >"$tmp/wildcard.rs" <<'EOF'
enum E { A, B }
pub fn f(e: E) -> i32 { match e { E::A => 1, _ => 0 } }
EOF
    cat >"$tmp/deny_warnings.rs" <<'EOF'
#![deny(warnings)]
pub fn f() {}
EOF
    cat >"$tmp/ok.rs" <<'EOF'
#[cfg(test)]
mod tests {
    #[test]
    fn t() { let v: Vec<i32> = Vec::new(); assert_eq!(v.first().unwrap(), None); }
}
EOF

    local rc=0
    for f in unsafe.rs unwrap.rs wildcard.rs deny_warnings.rs; do
        findings="$("$PY" -c "$SCANNER" --scan "$tmp/$f" 2>/dev/null)"
        if [ -n "$findings" ]; then
            echo "  [报错(符合预期)] $f: ${findings%%:* 禁止项*}"
        else
            echo "  [未报错(自检失败)] $f"
            rc=1
        fi
    done
    findings="$("$PY" -c "$SCANNER" --scan "$tmp/unsafe_allowed.rs" 2>/dev/null)"
    if [ -z "$findings" ]; then
        echo "  [通过(符合预期)] unsafe_allowed.rs: allow-unsafe 标记放行带理由的唯一 unsafe"
    else
        echo "  [误报(自检失败)] unsafe_allowed.rs: $findings"
        rc=1
    fi
    findings="$("$PY" -c "$SCANNER" --scan "$tmp/ok.rs" 2>/dev/null)"
    if [ -z "$findings" ]; then
        echo "  [通过(符合预期)] ok.rs: 测试代码里的 unwrap 与 #[cfg(test)] 块均被放行"
    else
        echo "  [误报(自检失败)] ok.rs: $findings"
        rc=1
    fi

    # F499+: 字符串里 URL 的 `//` 不能截断后续代码；`#[test]`/块字符串里的括号不能吞掉模块外代码；
    # 行注释里的 `/*`（如文档路径 `dir/*.json`）不能开启块注释；字符串里的单词不能误报。
    cat >"$tmp/url_let.rs" <<'EOF'
pub fn f(v: Option<u8>) -> u8 { let u = "https://example.test"; let _ = u; v.unwrap() }
EOF
    cat >"$tmp/row.rs" <<'EOF'
pub fn f(v: Option<u8>) -> u8 { let raw = r#"https://example.test/raw"#; let _ = raw; v.expect("x") }
EOF
    cat >"$tmp/strbrace.rs" <<'EOF'
#[cfg(test)]
mod tests { const S: &str = "{"; #[test] fn t() { Option::<u8>::None.unwrap(); } }
pub fn prod() { let v: Option<u8> = None; v.unwrap() }
EOF
    cat >"$tmp/modsemi.rs" <<'EOF'
#[cfg(test)]
mod tests;
pub fn prod() { let v: Option<u8> = None; v.unwrap() }
EOF
    cat >"$tmp/docglob.rs" <<'EOF'
//! 例：`fixtures/expected/*.json`
pub fn prod() { let v: Option<u8> = None; v.unwrap() }
EOF
    cat >"$tmp/string_words.rs" <<'EOF'
pub fn s() -> &'static str { "the words unsafe unwrap() panic!() appear only in a string" }
EOF
    for f in url_let.rs row.rs strbrace.rs modsemi.rs docglob.rs; do
        [ -f "$tmp/$f" ] || continue
        findings="$("$PY" -c "$SCANNER" --scan "$tmp/$f" 2>/dev/null)"
        if [ -z "$findings" ]; then
            echo "  [未报错(自检失败)] $f: 字符串/注释括号截断导致违规漏检"
            rc=1
        else
            echo "  [报错(符合预期)] $f"
        fi
    done
    findings="$("$PY" -c "$SCANNER" --scan "$tmp/string_words.rs" 2>/dev/null)"
    if [ -n "$findings" ]; then
        echo "  [误报(自检失败)] string_words.rs: $findings"
        rc=1
    else
        echo "  [通过(符合预期)] string_words.rs: 字符串内的关键字文本不误报"
    fi

    if [ "$rc" -eq 0 ]; then
        echo "SELF-TEST PASS"
    else
        echo "SELF-TEST FAIL"
    fi
    return "$rc"
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit $?
fi

if [ "${1:-}" = "--scan" ]; then
    exec "$PY" -c "$SCANNER" "$@"
fi
if [ "$#" -ne 0 ]; then
    echo "lint-banned: 用法: $0 [--self-test | --scan <files...>]" >&2
    exit 2
fi

mapfile -t files < <(scan_files)
if [ "${#files[@]}" -eq 0 ]; then
    echo "lint-banned: 未找到待检查的 .rs 文件"
    exit 2
fi

echo "lint-banned: 检查 ${#files[@]} 个文件"
findings="$("$PY" -c "$SCANNER" --scan "${files[@]}")"
status=$?
if [ "$status" -ne 0 ]; then
    echo "$findings"
    echo "lint-banned: FAILED"
    exit 1
fi
echo "lint-banned: OK"
exit 0