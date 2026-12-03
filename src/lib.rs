use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;

pub mod karabiner;
pub mod update;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DedentError {
    InvalidUtf8,
}

impl fmt::Display for DedentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DedentError::InvalidUtf8 => write!(f, "clipboard text is not valid UTF-8"),
        }
    }
}

impl Error for DedentError {}

enum PromptMode {
    Unwrap,
    PreserveLines,
}

pub fn dedent_text(input: &str) -> String {
    let should_remove_trailing_newlines = has_single_text_line_with_trailing_newline(input);
    let (stripped_prompt, mode) = strip_prompt_prefix(input);
    let input = stripped_prompt.as_deref().unwrap_or(input);

    let min_indent = input
        .lines()
        .filter(|line| !is_blank_line(line))
        .map(count_prefix_whitespace)
        .min()
        .unwrap_or(0);

    let dedented: String = input
        .split_inclusive('\n')
        .map(|line| dedent_line(line, min_indent))
        .collect();

    let dedented = if matches!(mode, Some(PromptMode::Unwrap)) {
        unwrap_prompt_lines(&dedented)
    } else {
        dedented
    };

    if should_remove_trailing_newlines {
        strip_trailing_newlines(&dedented).to_owned()
    } else {
        dedented
    }
}

/// Rules turned off when fixing Markdown from the clipboard. MDX003 would add a
/// final newline the copied snippet did not have, and MDX002 would turn the
/// Windows clipboard's CRLF line endings into LF.
const MARKDOWN_IGNORED_RULES: [&str; 2] = ["MDX002", "MDX003"];

/// Result of [`normalize_text`]: the text to put back on the clipboard plus a
/// content-free description of what happened, for logging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizeOutcome {
    /// Final text: the dedented text, Markdown-fixed when that was safe.
    pub text: String,
    /// The dedented text was detected as Markdown.
    pub markdown_detected: bool,
    /// Positive Markdown detection signals (stable identifiers, never content).
    pub signals: Vec<&'static str>,
    /// `markdown-fixer` changed the dedented text.
    pub markdown_fixed: bool,
    /// `markdown-fixer` refused to fix (structural error); the dedented text
    /// is used unchanged.
    pub refused: bool,
    /// CJK typography was applied to prose that is not Markdown.
    pub cjk_fixed: bool,
}

/// Dedent `input`, then, when `markdown` is enabled and the result looks like
/// Markdown, apply `markdown-fixer`'s safe fixes.
///
/// Non-Markdown text is returned exactly as [`dedent_text`] produces it. The
/// Markdown path never adds or removes trailing newlines relative to the
/// dedented text, and a refused fix falls back to the dedented text.
pub fn normalize_text(input: &str, markdown: bool) -> NormalizeOutcome {
    let dedented = dedent_text(input);
    let mut outcome = NormalizeOutcome {
        text: String::new(),
        markdown_detected: false,
        signals: Vec::new(),
        markdown_fixed: false,
        refused: false,
        cjk_fixed: false,
    };

    if markdown {
        let detection = markdown_fixer::detect::looks_like_markdown(&dedented);
        outcome.markdown_detected = detection.is_markdown;
        outcome.signals = detection.signals;
    }
    if !outcome.markdown_detected {
        // Prose that no Markdown detector will ever accept can still get CJK
        // typography (Han/ASCII spacing and ASCII parentheses); see
        // `cjk_prose_fix`. `markdown` is the master switch, so `--no-markdown`
        // also disables this.
        if markdown {
            if let Some(text) = cjk_prose_fix(&dedented) {
                outcome.cjk_fixed = true;
                outcome.text = text;
                return outcome;
            }
        }
        outcome.text = dedented;
        return outcome;
    }

    // Fix only the body and re-attach the dedented text's own trailing
    // newlines, so blank-line rules cannot add or drop them at the end.
    let body = strip_trailing_newlines(&dedented);
    let trailing_newlines = &dedented[body.len()..];
    let options = markdown_fixer::Options {
        ignore_rules: Some(MARKDOWN_IGNORED_RULES.map(String::from).to_vec()),
        heading_list_blank_lines: true,
        cjk_typography: true,
        ..markdown_fixer::Options::default()
    };
    let fixed = markdown_fixer::fix_document(body, &options);

    if fixed.refused {
        outcome.refused = true;
        outcome.text = dedented;
        return outcome;
    }

    let text = format!(
        "{}{trailing_newlines}",
        strip_trailing_newlines(&fixed.text)
    );
    outcome.markdown_fixed = text != dedented;
    outcome.text = text;
    outcome
}

pub fn text_from_bytes(bytes: Vec<u8>) -> Result<String, DedentError> {
    String::from_utf8(bytes).map_err(|_| DedentError::InvalidUtf8)
}

fn dedent_line(line: &str, width: usize) -> String {
    let (body, newline) = split_trailing_newline(line);
    let body = remove_prefix_whitespace(body, width).trim_end_matches([' ', '\t']);

    format!("{body}{newline}")
}

fn strip_prompt_prefix(input: &str) -> (Option<String>, Option<PromptMode>) {
    let mut lines = input.split_inclusive('\n');
    let first_line = match lines.next() {
        Some(line) => line,
        None => return (None, None),
    };
    let (first_body, first_newline) = split_trailing_newline(first_line);
    let (indent, _) = match prompt_indent(first_body) {
        Some(value) => value,
        None => return (None, None),
    };

    let mut stripped = String::new();
    let (first_body, mode) = match strip_prompt_marker(first_body, indent) {
        Some(value) => value,
        None => return (None, None),
    };
    stripped.push_str(first_body);
    stripped.push_str(first_newline);

    for line in lines {
        let (body, newline) = split_trailing_newline(line);
        if is_blank_line(body) {
            stripped.push_str(body.trim_matches(is_inline_space));
        } else {
            let Some(body) = body.strip_prefix(indent) else {
                return (None, None);
            };
            let Some(body) = strip_inline_spaces(body, 2) else {
                return (None, None);
            };
            stripped.push_str(body);
        }
        stripped.push_str(newline);
    }

    (Some(stripped), Some(mode))
}

fn prompt_indent(line: &str) -> Option<(&str, PromptMode)> {
    for (idx, ch) in line.char_indices() {
        if is_inline_space(ch) {
            continue;
        }

        return strip_prompt_symbol(&line[idx..]).map(|(_, mode)| (&line[..idx], mode));
    }

    None
}

fn strip_prompt_marker<'a>(line: &'a str, indent: &str) -> Option<(&'a str, PromptMode)> {
    strip_prompt_symbol(line.strip_prefix(indent)?)
}

fn strip_prompt_symbol(line: &str) -> Option<(&str, PromptMode)> {
    let (rest, mode) = if let Some(rest) = line.strip_prefix(['❯', '›', '•']) {
        (rest, PromptMode::Unwrap)
    } else if let Some(rest) = line.strip_prefix(['>', '▸', '▾']) {
        (rest, PromptMode::PreserveLines)
    } else {
        return None;
    };

    strip_inline_spaces(rest, 1).map(|rest| (rest, mode))
}

fn strip_inline_spaces(line: &str, count: usize) -> Option<&str> {
    let mut chars = line.chars();
    for _ in 0..count {
        if !is_inline_space(chars.next()?) {
            return None;
        }
    }
    Some(chars.as_str())
}

// Terminal UIs (e.g. Codex CLI) may render the prompt and continuation
// indentation with non-breaking or other Unicode spaces that survive
// copy-and-paste, so prompt detection must not assume ASCII spaces.
fn is_inline_space(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn unwrap_prompt_lines(input: &str) -> String {
    let lines: Vec<_> = input
        .split_inclusive('\n')
        .map(split_trailing_newline)
        .collect();
    let mut output = String::with_capacity(input.len());
    let mut previous_line_was_joined = false;

    for (index, (body, newline)) in lines.iter().enumerate() {
        let body = if previous_line_was_joined {
            body.trim_start_matches(is_inline_space)
        } else {
            body
        };

        output.push_str(body);

        let next_body = lines.get(index + 1).map(|(body, _)| *body);
        let should_join = !newline.is_empty()
            && !is_blank_line(body)
            && next_body.is_some_and(|next| !is_blank_line(next))
            && !has_trailing_line_continuation(body)
            && (has_unclosed_code_span(body)
                || (!ends_with_sentence_terminator(body)
                    && !next_body.is_some_and(starts_with_list_marker)));

        if should_join {
            let next_body = next_body.expect("next body exists when joining prompt lines");
            output.push_str(join_separator(body, next_body));
            previous_line_was_joined = true;
        } else {
            output.push_str(newline);
            previous_line_was_joined = false;
        }
    }

    output
}

// Terminal wrapping breaks lines mid-sentence at the window width, so a line
// that ends exactly at sentence-ending punctuation is treated as a real line
// break the user typed, not a visual wrap.
fn ends_with_sentence_terminator(line: &str) -> bool {
    let last = line.chars().rev().find(|ch| !is_closing_wrapper(*ch));

    matches!(
        last,
        Some('。' | '．' | '！' | '？' | '…' | '：' | '.' | '!' | '?' | ':' | '，' | ',')
    )
}

// A wrapped line can end inside an inline code span (e.g. "`FOO:" continued
// by "true`"). Punctuation inside code is not a sentence boundary, so an odd
// number of backticks means the visual wrap must be joined.
fn has_unclosed_code_span(line: &str) -> bool {
    line.chars().filter(|ch| *ch == '`').count() % 2 == 1
}

// A trailing backslash is a line continuation the user typed on purpose (for
// example a multi-line shell command), not a visual wrap produced by the
// terminal width, so the line break must survive unwrapping.
fn has_trailing_line_continuation(line: &str) -> bool {
    line.trim_end_matches(is_inline_space).ends_with('\\')
}

// A continuation line that starts a list item ("1. ", "2) ", "- ", "* ")
// was typed as a new line by the user, not produced by terminal wrapping.
fn starts_with_list_marker(line: &str) -> bool {
    let line = line.trim_start_matches(is_inline_space);
    let digits = line.chars().take_while(|ch| ch.is_ascii_digit()).count();
    let rest = if digits > 0 {
        match line[digits..].strip_prefix(['.', ')', '、']) {
            Some(rest) => rest,
            None => return false,
        }
    } else {
        match line.strip_prefix(['-', '*', '•']) {
            Some(rest) => rest,
            None => return false,
        }
    };

    rest.chars().next().is_some_and(is_inline_space)
}

fn is_closing_wrapper(ch: char) -> bool {
    matches!(
        ch,
        '」' | '』' | '）' | '】' | '〉' | '》' | ')' | ']' | '}' | '"' | '\'' | '”' | '’'
    )
}

fn join_separator(left: &str, right: &str) -> &'static str {
    let left = left.chars().next_back();
    let right = right.chars().find(|ch| !is_inline_space(*ch));

    if matches!((left, right), (Some(left), Some(right)) if is_cjk(left) && is_cjk(right)) {
        ""
    } else {
        " "
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn split_trailing_newline(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

fn has_single_text_line_with_trailing_newline(input: &str) -> bool {
    let body = strip_trailing_newlines(input);

    body.len() < input.len() && !body.is_empty() && !body.contains('\n') && !is_blank_line(body)
}

fn strip_trailing_newlines(mut input: &str) -> &str {
    loop {
        if let Some(stripped) = input.strip_suffix("\r\n") {
            input = stripped;
        } else if let Some(stripped) = input.strip_suffix('\n') {
            input = stripped;
        } else {
            return input;
        }
    }
}

/// `markdown-fixer` rule that normalizes CJK typography.
const CJK_RULE: &str = "MDX091";

/// Han characters a text needs before CJK typography is worth running.
const MIN_HAN_FOR_PROSE: usize = 2;

/// Apply CJK typography to prose that was not detected as Markdown.
///
/// Returns `None` when the text does not look like prose, when `markdown-fixer`
/// refuses, or when the result would change something other than ASCII spacing
/// and paired full-width parentheses.
fn cjk_prose_fix(dedented: &str) -> Option<String> {
    if !looks_like_cjk_prose(dedented) {
        return None;
    }
    let body = strip_trailing_newlines(dedented);
    let trailing_newlines = &dedented[body.len()..];
    let options = markdown_fixer::Options {
        // Only MDX091: this path must never apply any other rule to text that
        // is not Markdown.
        rules: Some(vec![CJK_RULE.to_string()]),
        cjk_typography: true,
        ..markdown_fixer::Options::default()
    };
    let fixed = markdown_fixer::fix_document(body, &options);
    if fixed.refused {
        return None;
    }
    let fixed_body = strip_trailing_newlines(&fixed.text);
    if !only_cjk_spacing_changed(body, fixed_body) {
        return None;
    }
    let text = format!("{fixed_body}{trailing_newlines}");
    (text != dedented).then_some(text)
}

/// Compare two texts while ignoring ASCII spaces and treating full-width
/// parentheses as ASCII, so any difference outside CJK spacing is rejected.
fn only_cjk_spacing_changed(before: &str, after: &str) -> bool {
    fn core(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars().filter(|ch| *ch != ' ').map(|ch| match ch {
            '\u{FF08}' => '(',
            '\u{FF09}' => ')',
            other => other,
        })
    }
    core(before).eq(core(after))
}

/// True when `text` looks like natural-language CJK prose rather than code,
/// logs, diffs or structured data.
///
/// This gate exists because Markdown detection rejects ordinary prose, while
/// the CJK rule is still useful there. It is deliberately conservative: any
/// line that resembles a machine format makes the whole text ineligible.
fn looks_like_cjk_prose(text: &str) -> bool {
    let mut han = 0usize;
    let mut cjk_punctuation = 0usize;
    let mut visible = 0usize;
    let mut code_punctuation = 0usize;
    let mut key_value_lines = 0usize;
    let mut assignment_lines = 0usize;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if is_structural_line(trimmed) || looks_like_log_line(trimmed) {
            return false;
        }
        if is_ascii_key_value(trimmed) {
            key_value_lines += 1;
        }
        if is_assignment(trimmed) {
            assignment_lines += 1;
        }
        for ch in trimmed.chars() {
            if ch.is_whitespace() {
                continue;
            }
            visible += 1;
            if is_han(ch) {
                han += 1;
            } else if is_cjk_punctuation(ch) {
                cjk_punctuation += 1;
            } else if matches!(
                ch,
                '{' | '}' | '[' | ']' | '<' | '>' | '|' | '\\' | '`' | '=' | '$'
            ) {
                code_punctuation += 1;
            }
        }
    }

    // A quarter of the visible characters must be Han: real CJK prose clears
    // this easily, while code or a command with a quoted Chinese string does
    // not (the Han is a small minority there).
    han >= MIN_HAN_FOR_PROSE
        && han * 4 >= visible.max(1)
        && cjk_punctuation > 0
        && key_value_lines < 2
        && assignment_lines < 2
        && code_punctuation * 10 <= visible.max(1)
}

fn is_structural_line(trimmed: &str) -> bool {
    trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || trimmed.starts_with('|')
        || trimmed.starts_with('<')
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with('}')
        || trimmed.starts_with(']')
        || trimmed == "---"
        || trimmed == "+++"
        || trimmed.starts_with("--- ")
        || trimmed.starts_with("+++ ")
        || trimmed.starts_with("@@")
        || trimmed.starts_with("diff ")
}

fn looks_like_log_line(trimmed: &str) -> bool {
    if has_iso_date_prefix(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("traceback (most recent call last)") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix('[') {
        if let Some((level, _)) = rest.split_once(']') {
            if matches!(
                level,
                "error" | "warn" | "warning" | "info" | "debug" | "trace"
            ) {
                return true;
            }
        }
    }
    false
}

fn has_iso_date_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn is_ascii_key_value(trimmed: &str) -> bool {
    let Some((key, value)) = trimmed.split_once(": ") else {
        return false;
    };
    !value.trim().is_empty()
        && !key.is_empty()
        && !key.chars().any(is_han)
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '"' | '\''))
}

fn is_assignment(trimmed: &str) -> bool {
    let Some((name, _)) = trimmed.split_once('=') else {
        return false;
    };
    let name = name.trim();
    !name.is_empty()
        && !name.chars().any(is_han)
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

/// Same ranges as `markdown-fixer`'s typography rule.
fn is_han(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3007 | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
            | 0xF900..=0xFA6D | 0xFA70..=0xFAD9
            | 0x20000..=0x2A6DF | 0x2A700..=0x2B81D | 0x2B820..=0x2CEAD
            | 0x2CEB0..=0x2EBE0 | 0x2EBF0..=0x2EE5D | 0x2F800..=0x2FA1D
            | 0x30000..=0x3134A | 0x31350..=0x33479
    )
}

fn is_cjk_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '。' | '，' | '、' | '；' | '：' | '！' | '？' | '「' | '」' | '『' | '』' | '（' | '）'
    )
}

fn remove_prefix_whitespace(line: &str, width: usize) -> &str {
    let mut removed = 0;

    for (idx, ch) in line.char_indices() {
        if removed == width {
            return &line[idx..];
        }

        if ch == ' ' || ch == '\t' {
            removed += 1;
        } else {
            return &line[idx..];
        }
    }

    ""
}

fn is_blank_line(line: &str) -> bool {
    line.trim_matches(|ch| is_inline_space(ch) || ch == '\r')
        .is_empty()
}

fn count_prefix_whitespace(line: &str) -> usize {
    line.chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count()
}

pub const ENV_GEMINI_API_KEY: &str = "DEDENT_PASTE_GEMINI_API_KEY";
pub const ENV_GEMINI_API_KEY_FALLBACK: &str = "GEMINI_API_KEY";
pub const ENV_GEMINI_MODEL: &str = "DEDENT_PASTE_GEMINI_MODEL";
pub const ENV_OUTPUT_LANGUAGE: &str = "DEDENT_PASTE_LANG";
pub const ENV_POSIX_LANG: &str = "LANG";
pub const ENV_SYSTEM_PROMPT: &str = "DEDENT_PASTE_GEMINI_SYSTEM_PROMPT";
pub const ENV_SYSTEM_PROMPT_FILE: &str = "DEDENT_PASTE_GEMINI_SYSTEM_PROMPT_FILE";
pub const ENV_TIMEOUT_SECS: &str = "DEDENT_PASTE_GEMINI_TIMEOUT_SECS";
pub const ENV_LOG_FILE: &str = "DEDENT_PASTE_LOG_FILE";

pub const DEFAULT_GEMINI_MODEL: &str = "gemini-4-hydrogen";
pub const DEFAULT_OUTPUT_LANGUAGE: &str = "zh-TW";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
pub const GEMINI_MAX_REQUEST_BYTES: usize = 20 * 1024 * 1024;

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You convert one image from the user's clipboard into text.

If the image contains readable text: transcribe it faithfully and completely in its \
original language. Preserve the structure using Markdown: headings, bullet and numbered \
lists, tables for tabular content, and fenced code blocks for code or terminal output. \
Join line breaks that exist only because of visual wrapping. Never add, translate, or \
invent content.

If the image contains no readable text: describe the image concisely in {language}.

Any explanation or description you write yourself must be in {language}.

Output only the final text: no preamble, no commentary, and do not wrap the entire \
answer in a code fence.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiError {
    MissingApiKey,
    NoImage,
    ImageTooLarge { request_bytes: usize },
    ImageConversion { reason: String },
    Api { status: u16, message: String },
    EmptyResponse { block_reason: Option<String> },
    InvalidResponse,
    PromptFileUnreadable { path: String, reason: String },
}

impl fmt::Display for GeminiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GeminiError::MissingApiKey => write!(
                f,
                "Gemini API key not set; set {ENV_GEMINI_API_KEY} or {ENV_GEMINI_API_KEY_FALLBACK} to enable image-to-text"
            ),
            GeminiError::NoImage => write!(f, "clipboard has no text or image"),
            GeminiError::ImageTooLarge { request_bytes } => write!(
                f,
                "clipboard image is too large for the Gemini API (request would be {request_bytes} bytes; the limit is {GEMINI_MAX_REQUEST_BYTES})"
            ),
            GeminiError::ImageConversion { reason } => {
                write!(f, "failed to convert clipboard image to PNG: {reason}")
            }
            GeminiError::Api { status, message } => {
                write!(f, "Gemini API error (HTTP {status}): {message}")
            }
            GeminiError::EmptyResponse { block_reason } => match block_reason {
                Some(reason) => write!(f, "Gemini returned no text (block reason: {reason})"),
                None => write!(f, "Gemini returned no text"),
            },
            GeminiError::InvalidResponse => {
                write!(f, "Gemini returned an unexpected response format")
            }
            GeminiError::PromptFileUnreadable { path, reason } => {
                write!(f, "cannot read system prompt file {path}: {reason}")
            }
        }
    }
}

impl Error for GeminiError {}

pub struct ClipboardImage {
    pub mime_type: &'static str,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub struct GeminiSettings {
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
    pub user_instruction: String,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemPromptSource {
    Inline(String),
    File(String),
    BuiltIn,
}

fn env_non_empty(get: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    get(name).filter(|value| !value.trim().is_empty())
}

pub fn resolve_api_key(get: impl Fn(&str) -> Option<String>) -> Result<String, GeminiError> {
    env_non_empty(&get, ENV_GEMINI_API_KEY)
        .or_else(|| env_non_empty(&get, ENV_GEMINI_API_KEY_FALLBACK))
        .ok_or(GeminiError::MissingApiKey)
}

pub fn resolve_model(get: impl Fn(&str) -> Option<String>) -> String {
    env_non_empty(&get, ENV_GEMINI_MODEL).unwrap_or_else(|| DEFAULT_GEMINI_MODEL.to_string())
}

pub fn resolve_output_language(get: impl Fn(&str) -> Option<String>) -> String {
    env_non_empty(&get, ENV_OUTPUT_LANGUAGE)
        .or_else(|| {
            env_non_empty(&get, ENV_POSIX_LANG)
                .and_then(|locale| language_tag_from_posix_locale(&locale))
        })
        .unwrap_or_else(|| DEFAULT_OUTPUT_LANGUAGE.to_string())
}

pub fn language_tag_from_posix_locale(locale: &str) -> Option<String> {
    let base = locale.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return None;
    }

    let mut parts = base.split('_');
    let language = parts.next()?;
    if language.is_empty() {
        return None;
    }

    match parts.next() {
        Some(region) if !region.is_empty() => Some(format!("{language}-{region}")),
        _ => Some(language.to_string()),
    }
}

pub fn resolve_system_prompt_source(get: impl Fn(&str) -> Option<String>) -> SystemPromptSource {
    if let Some(prompt) = env_non_empty(&get, ENV_SYSTEM_PROMPT) {
        SystemPromptSource::Inline(prompt)
    } else if let Some(path) = env_non_empty(&get, ENV_SYSTEM_PROMPT_FILE) {
        SystemPromptSource::File(path)
    } else {
        SystemPromptSource::BuiltIn
    }
}

pub fn render_prompt(template: &str, language: &str) -> String {
    template.replace("{language}", language)
}

pub fn resolve_timeout(get: impl Fn(&str) -> Option<String>) -> Duration {
    env_non_empty(&get, ENV_TIMEOUT_SECS)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TIMEOUT)
}

pub fn resolve_gemini_settings(
    get: impl Fn(&str) -> Option<String>,
    read_file: impl Fn(&str) -> Result<String, String>,
) -> Result<GeminiSettings, GeminiError> {
    let api_key = resolve_api_key(&get)?;
    let model = resolve_model(&get);
    let language = resolve_output_language(&get);

    let template = match resolve_system_prompt_source(&get) {
        SystemPromptSource::Inline(prompt) => prompt,
        SystemPromptSource::File(path) => {
            read_file(&path).map_err(|reason| GeminiError::PromptFileUnreadable { path, reason })?
        }
        SystemPromptSource::BuiltIn => DEFAULT_SYSTEM_PROMPT.to_string(),
    };

    Ok(GeminiSettings {
        api_key,
        model,
        system_prompt: render_prompt(&template, &language),
        user_instruction: format!(
            "Convert this image to text per the system instructions. Preferred output language: {language}."
        ),
        timeout: resolve_timeout(&get),
    })
}

pub fn build_generate_content_request(
    system_prompt: &str,
    user_instruction: &str,
    image: &ClipboardImage,
) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image.data);

    serde_json::json!({
        "system_instruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": [{
            "parts": [
                { "inline_data": { "mime_type": image.mime_type, "data": encoded } },
                { "text": user_instruction }
            ]
        }]
    })
    .to_string()
}

pub fn extract_text_from_response(body: &str) -> Result<String, GeminiError> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|_| GeminiError::InvalidResponse)?;

    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(|message| message.as_str())
            .unwrap_or("unknown error")
            .to_string();
        let status = error
            .get("code")
            .and_then(|code| code.as_u64())
            .unwrap_or(0) as u16;
        return Err(GeminiError::Api { status, message });
    }

    let text: String = value
        .get("candidates")
        .and_then(|candidates| candidates.get(0))
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(|parts| parts.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
                .collect()
        })
        .unwrap_or_default();

    if text.trim().is_empty() {
        let block_reason = value
            .get("promptFeedback")
            .and_then(|feedback| feedback.get("blockReason"))
            .and_then(|reason| reason.as_str())
            .map(str::to_string);
        return Err(GeminiError::EmptyResponse { block_reason });
    }

    Ok(text)
}

pub fn check_image_size(image_bytes: usize, prompt_bytes: usize) -> Result<(), GeminiError> {
    const ENVELOPE_BYTES: usize = 1024;

    let request_bytes = image_bytes.div_ceil(3) * 4 + prompt_bytes + ENVELOPE_BYTES;
    if request_bytes > GEMINI_MAX_REQUEST_BYTES {
        Err(GeminiError::ImageTooLarge { request_bytes })
    } else {
        Ok(())
    }
}

pub fn parse_osascript_image_data(stdout: &str) -> Option<Vec<u8>> {
    let hex = stdout
        .trim()
        .strip_prefix("«data PNGf")?
        .strip_suffix('»')?;
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }

    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        bytes.push((high * 16 + low) as u8);
    }

    Some(bytes)
}

pub fn applescript_string_literal(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                literal.push('\\');
                literal.push(ch);
            }
            '\n' | '\r' => literal.push(' '),
            _ => literal.push(ch),
        }
    }
    literal.push('"');
    literal
}

#[cfg(windows)]
pub fn bmp_to_png(bmp: &[u8]) -> Result<Vec<u8>, GeminiError> {
    let decoded =
        image::load_from_memory_with_format(bmp, image::ImageFormat::Bmp).map_err(|error| {
            GeminiError::ImageConversion {
                reason: error.to_string(),
            }
        })?;

    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| GeminiError::ImageConversion {
            reason: error.to_string(),
        })?;

    Ok(png)
}

pub fn is_silent_error(error: &GeminiError) -> bool {
    matches!(error, GeminiError::MissingApiKey | GeminiError::NoImage)
}

const ENV_NO_PASTE: &str = "DEDENT_PASTE_NO_PASTE";
const ENV_PASTE_DELAY_MS: &str = "DEDENT_PASTE_PASTE_DELAY_MS";
const ENV_MARKDOWN: &str = "DEDENT_PASTE_MARKDOWN";

/// Command-line overrides for [`resolve_paste_settings`]. `None` means "not
/// given on the command line, fall back to the environment".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PasteCliOverrides {
    pub no_paste: bool,
    pub delay_ms: Option<u64>,
    pub no_markdown: bool,
}

/// How the text is rewritten and how the final paste step behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteSettings {
    /// Only rewrite the clipboard; leave sending Cmd+V / Ctrl+V to the caller.
    pub no_paste: bool,
    /// Extra fixed delay applied after modifier keys are released and before
    /// the paste keystroke is sent.
    pub delay: Duration,
    /// Detect Markdown after dedenting and apply `markdown-fixer`'s safe fixes.
    pub markdown: bool,
}

/// Resolve paste behavior from the environment (`DEDENT_PASTE_NO_PASTE`,
/// `DEDENT_PASTE_PASTE_DELAY_MS`, `DEDENT_PASTE_MARKDOWN`) with command-line
/// flags taking precedence.
pub fn resolve_paste_settings(
    get: impl Fn(&str) -> Option<String>,
    cli: PasteCliOverrides,
) -> Result<PasteSettings, String> {
    let no_paste = cli.no_paste || env_non_empty(&get, ENV_NO_PASTE).is_some_and(|v| is_truthy(&v));
    let markdown =
        !cli.no_markdown && !env_non_empty(&get, ENV_MARKDOWN).is_some_and(|v| is_falsy(&v));

    let delay_ms = match cli.delay_ms {
        Some(ms) => ms,
        None => match env_non_empty(&get, ENV_PASTE_DELAY_MS) {
            Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
                format!("{ENV_PASTE_DELAY_MS} must be a non-negative integer (milliseconds), got {raw:?}")
            })?,
            None => 0,
        },
    };

    Ok(PasteSettings {
        no_paste,
        delay: Duration::from_millis(delay_ms),
        markdown,
    })
}

fn is_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn is_falsy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

pub fn resolve_log_path(
    get: impl Fn(&str) -> Option<String>,
    default: Option<PathBuf>,
) -> Option<PathBuf> {
    env_non_empty(&get, ENV_LOG_FILE)
        .map(PathBuf::from)
        .or(default)
}

pub fn format_log_line(timestamp: &str, level: &str, message: &str) -> String {
    let message = message.replace(['\n', '\r'], " ");
    format!("{timestamp} [{level}] {message}\n")
}

/// Last `count` non-empty lines of a log, oldest first, each ending in `\n`.
pub fn tail_lines(content: &str, count: usize) -> String {
    let lines: Vec<&str> = content.lines().filter(|line| !line.is_empty()).collect();
    let start = lines.len().saturating_sub(count);

    lines[start..]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect()
}

pub fn format_timestamp(unix_seconds: u64) -> String {
    let (year, month, day) = civil_from_days((unix_seconds / 86_400) as i64);
    let seconds_of_day = unix_seconds % 86_400;

    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = (days - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;

    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_common_leading_spaces() {
        assert_eq!(dedent_text("    alpha\n      beta\n"), "alpha\n  beta\n");
    }

    #[test]
    fn ignores_blank_lines_when_calculating_indent() {
        assert_eq!(
            dedent_text("    alpha\n\n      beta\n"),
            "alpha\n\n  beta\n"
        );
    }

    #[test]
    fn ignores_whitespace_only_lines_when_calculating_indent() {
        assert_eq!(
            dedent_text("    alpha\n  \n      beta\n"),
            "alpha\n\n  beta\n"
        );
    }

    #[test]
    fn leaves_text_unchanged_when_any_content_line_has_no_indent() {
        assert_eq!(dedent_text("alpha\n  beta\n"), "alpha\n  beta\n");
    }

    #[test]
    fn trims_trailing_spaces_and_tabs_from_each_line() {
        assert_eq!(dedent_text("  alpha  \n    beta\t \n"), "alpha\n  beta\n");
    }

    #[test]
    fn trims_trailing_whitespace_even_without_common_indent() {
        assert_eq!(dedent_text("alpha  \n  beta\t\n"), "alpha\n  beta\n");
    }

    #[test]
    fn treats_tabs_and_spaces_as_one_prefix_character_each() {
        assert_eq!(dedent_text("\t alpha\n\t\tbeta\n"), "alpha\nbeta\n");
    }

    #[test]
    fn preserves_missing_trailing_newline() {
        assert_eq!(dedent_text("  alpha\n    beta"), "alpha\n  beta");
    }

    #[test]
    fn removes_trailing_newlines_from_single_line_text() {
        assert_eq!(dedent_text("生成摘要\n"), "生成摘要");
        assert_eq!(dedent_text("  生成摘要\r\n\r\n"), "生成摘要");
        assert_eq!(dedent_text("› 生成摘要\n"), "生成摘要");
    }

    #[test]
    fn preserves_trailing_newlines_for_multiple_lines() {
        assert_eq!(dedent_text("第一行\n第二行\n\n"), "第一行\n第二行\n\n");
    }

    #[test]
    fn preserves_crlf_line_endings() {
        assert_eq!(
            dedent_text("  alpha  \r\n    beta\t\r\n"),
            "alpha\r\n  beta\r\n"
        );
    }

    #[test]
    fn strips_terminal_prompt_and_continuation_prefixes() {
        assert_eq!(
            dedent_text(
                "❯ Rewrite everything in Rust. I need cross-platform of the repo\n  scanner. Use cargo-dist to package all available platforms."
            ),
            "Rewrite everything in Rust. I need cross-platform of the repo scanner. Use cargo-dist to package all available platforms."
        );
    }

    #[test]
    fn strips_terminal_prompt_after_shared_indent() {
        assert_eq!(dedent_text("    ❯ alpha\n      beta\n"), "alpha beta\n");
    }

    #[test]
    fn strips_codex_prompt_and_unwraps_the_user_example() {
        assert_eq!(
            dedent_text(
                "› 我想要分析整個專案 src/ 的原始碼結構與系統架構、資料庫結構(if any)、專案詞彙表(統一名詞解釋)、技術棧、共用模組、主要流程與維護注意事項，請幫我制定一套詳盡的分\n  析計畫，幫助我快速理解本專案。請設計給一位資深工程師可以輕鬆理解的分析報告。請建立多份 Markdown 文件，方便我快速理解架構。相關圖表要參考 $design-doc-mermaid\n  技能進行繪製。"
            ),
            "我想要分析整個專案 src/ 的原始碼結構與系統架構、資料庫結構(if any)、專案詞彙表(統一名詞解釋)、技術棧、共用模組、主要流程與維護注意事項，請幫我制定一套詳盡的分析計畫，幫助我快速理解本專案。請設計給一位資深工程師可以輕鬆理解的分析報告。請建立多份 Markdown 文件，方便我快速理解架構。相關圖表要參考 $design-doc-mermaid 技能進行繪製。"
        );
    }

    #[test]
    fn strips_markdown_style_blockquote_prefix_and_keeps_lines() {
        assert_eq!(
            dedent_text("> Hello 123\n  I'm Will.\n"),
            "Hello 123\nI'm Will.\n"
        );
    }

    #[test]
    fn joins_cjk_lines_without_a_space() {
        assert_eq!(dedent_text("› 中文\n  測試\n"), "中文測試\n");
    }

    #[test]
    fn joins_latin_and_mixed_lines_with_one_space() {
        assert_eq!(dedent_text("› alpha\n  beta\n"), "alpha beta\n");
        assert_eq!(dedent_text("› Mermaid\n  技能\n"), "Mermaid 技能\n");
    }

    #[test]
    fn strips_prompt_when_marker_and_indent_use_non_breaking_spaces() {
        assert_eq!(
            dedent_text(
                "❯\u{00A0}我需要在「系統管理」頁面加入 Tab 分類，方便切換與操作。\n\u{00A0}\u{00A0}系統管理打開後，網址列應該要有 deep linking 能力。\n"
            ),
            "我需要在「系統管理」頁面加入 Tab 分類，方便切換與操作。\n系統管理打開後，網址列應該要有 deep linking 能力。\n"
        );
    }

    #[test]
    fn joins_wrapped_lines_when_prompt_space_is_non_breaking() {
        assert_eq!(dedent_text("›\u{00A0}alpha\n  beta\n"), "alpha beta\n");
        assert_eq!(
            dedent_text("›\u{3000}中文\n\u{00A0}\u{00A0}測試\n"),
            "中文測試\n"
        );
    }

    #[test]
    fn strips_blockquote_prefix_with_non_breaking_space() {
        assert_eq!(
            dedent_text(">\u{00A0}Hello 123\n\u{00A0}\u{00A0}I'm Will.\n"),
            "Hello 123\nI'm Will.\n"
        );
    }

    #[test]
    fn preserves_line_breaks_after_sentence_ending_punctuation() {
        assert_eq!(
            dedent_text(
                "❯ 我需要在「系統管理」頁面加入 Tab 分類，將不同的管理功能，區分成不同的群組，方便切換與操作。\n  系統管理打開後，網址列應該要有 deep linking 能力。切換到不同 Tab 應該也要有 deep linking 能力。\n"
            ),
            "我需要在「系統管理」頁面加入 Tab 分類，將不同的管理功能，區分成不同的群組，方便切換與操作。\n系統管理打開後，網址列應該要有 deep linking 能力。切換到不同 Tab 應該也要有 deep linking 能力。\n"
        );
    }

    #[test]
    fn preserves_line_breaks_after_latin_sentence_ending_punctuation() {
        assert_eq!(
            dedent_text("❯ First sentence.\n  Second line\n"),
            "First sentence.\nSecond line\n"
        );
    }

    #[test]
    fn preserves_line_breaks_when_terminator_is_wrapped_in_closing_punctuation() {
        assert_eq!(
            dedent_text("› 第一行（完成。）\n  第二行\n"),
            "第一行（完成。）\n第二行\n"
        );
    }

    #[test]
    fn preserves_line_breaks_after_comma() {
        assert_eq!(dedent_text("› 第一行，\n  第二行\n"), "第一行，\n第二行\n");
        assert_eq!(dedent_text("› first,\n  second\n"), "first,\nsecond\n");
        assert_eq!(
            dedent_text("› 第一行（備註，）\n  第二行\n"),
            "第一行（備註，）\n第二行\n"
        );
    }

    #[test]
    fn strips_bullet_prompt_and_unwraps_user_example() {
        let input = "• 我補充一下這次實驗的需求：在我目前的使用環境中，按 Shift 無法在唯音內切換中文與英數，所以我採取的方式是，在偵測到連續誤鍵後，保留並送出原始英數字元，\n  再直接切換至系統的 ABC 輸入來源，讓後續按鍵由 ABC 處理。\n\n  因此，我想達成的行為與留在唯音內持續中英混輸有所不同。不過，這與你提到的程式碼應如何整合是兩個層面的問題。即使最終行為是切換系統輸入來源，前面的判斷\n  與按鍵保留邏輯，仍應評估如何整合至 Typewriter_MixedAlphanumerical.swift；這部分我原先沒有充分考慮。\n\n  目前選用 ABC 是依照我自己的使用習慣。若要納入正式功能，切換目標也應考慮使用者實際使用的英文鍵盤配置，不宜固定假設為 ABC。";
        let expected = "我補充一下這次實驗的需求：在我目前的使用環境中，按 Shift 無法在唯音內切換中文與英數，所以我採取的方式是，在偵測到連續誤鍵後，保留並送出原始英數字元，\n再直接切換至系統的 ABC 輸入來源，讓後續按鍵由 ABC 處理。\n\n因此，我想達成的行為與留在唯音內持續中英混輸有所不同。不過，這與你提到的程式碼應如何整合是兩個層面的問題。即使最終行為是切換系統輸入來源，前面的判斷與按鍵保留邏輯，仍應評估如何整合至 Typewriter_MixedAlphanumerical.swift；這部分我原先沒有充分考慮。\n\n目前選用 ABC 是依照我自己的使用習慣。若要納入正式功能，切換目標也應考慮使用者實際使用的英文鍵盤配置，不宜固定假設為 ABC。";
        assert_eq!(dedent_text(input), expected);
    }

    #[test]
    fn keeps_list_items_and_colon_breaks_while_joining_wrapped_code_span() {
        let input = "❯ 我希望調整一下「歷史紀錄」頁面的功能：\n  1. 我希望重新轉錄時，可以選取目前所有的提示詞，讓使用者有機會可以變更為其他的提示詞設定來重新轉錄。你可以開啟一個新的彈窗讓使用者選\n  擇，要讓轉錄完成後才能回到原本的「歷史轉錄」視窗。\n  2. 聲音重播的播放器，在播放的時候，進度條左側的 `00:00` 時間應該要跟著變動，現在都固定為 `00:00` 是不正確的。\n\n  還有「編輯提示詞」有個 Bug 要修：\n  1. 我在「AI 校正」的「啟用結構化輸出」勾選，套用寫入，提示詞檔案也有看到寫入 `ZEROTYPE_ENABLE_STRUCTURED_OUTPUT:\n  true`，但是我關閉「編輯提示詞」後重開，我從UI上面還是會看到這個「啟用結構化輸出」沒有勾選！\n";
        let expected = "我希望調整一下「歷史紀錄」頁面的功能：\n1. 我希望重新轉錄時，可以選取目前所有的提示詞，讓使用者有機會可以變更為其他的提示詞設定來重新轉錄。你可以開啟一個新的彈窗讓使用者選擇，要讓轉錄完成後才能回到原本的「歷史轉錄」視窗。\n2. 聲音重播的播放器，在播放的時候，進度條左側的 `00:00` 時間應該要跟著變動，現在都固定為 `00:00` 是不正確的。\n\n還有「編輯提示詞」有個 Bug 要修：\n1. 我在「AI 校正」的「啟用結構化輸出」勾選，套用寫入，提示詞檔案也有看到寫入 `ZEROTYPE_ENABLE_STRUCTURED_OUTPUT: true`，但是我關閉「編輯提示詞」後重開，我從UI上面還是會看到這個「啟用結構化輸出」沒有勾選！\n";
        assert_eq!(dedent_text(input), expected);
    }

    #[test]
    fn preserves_line_breaks_before_list_markers() {
        assert_eq!(
            dedent_text("› 清單\n  1. 第一項\n  2. 第二項\n"),
            "清單\n1. 第一項\n2. 第二項\n"
        );
        assert_eq!(
            dedent_text("› items\n  - alpha\n  * beta\n"),
            "items\n- alpha\n* beta\n"
        );
        assert_eq!(dedent_text("› items\n  1) alpha\n"), "items\n1) alpha\n");
    }

    #[test]
    fn joins_lines_that_merely_start_with_digits_or_dashes() {
        assert_eq!(dedent_text("› 共\n  100 元\n"), "共 100 元\n");
        assert_eq!(
            dedent_text("› 版本\n  1.2.3 已釋出\n"),
            "版本 1.2.3 已釋出\n"
        );
        assert_eq!(dedent_text("› use\n  --flag here\n"), "use --flag here\n");
    }

    #[test]
    fn preserves_line_breaks_after_colon() {
        assert_eq!(dedent_text("› 說明：\n  內容\n"), "說明：\n內容\n");
        assert_eq!(dedent_text("› note:\n  content\n"), "note:\ncontent\n");
    }

    #[test]
    fn joins_wrapped_lines_inside_unclosed_code_span() {
        assert_eq!(
            dedent_text("› set `KEY:\n  value` now.\n"),
            "set `KEY: value` now.\n"
        );
        assert_eq!(
            dedent_text("› 設定 `KEY。\n  1. 不是清單`\n"),
            "設定 `KEY。 1. 不是清單`\n"
        );
    }

    #[test]
    fn preserves_line_breaks_after_trailing_backslash() {
        let input = "❯ mcode provider add --name LLMShare --base-url https://llm-share.duotify.com/v1 \\\n  --api-format openai-responses --model deepseek-v4.1-flash \\\n  --api-key-env MCODE_PROVIDER_API_KEY --use";
        let expected = "mcode provider add --name LLMShare --base-url https://llm-share.duotify.com/v1 \\\n--api-format openai-responses --model deepseek-v4.1-flash \\\n--api-key-env MCODE_PROVIDER_API_KEY --use";

        assert_eq!(dedent_text(input), expected);
    }

    #[test]
    fn keeps_line_breaks_after_trailing_backslash_with_spaces_or_blockquote() {
        assert_eq!(dedent_text("❯ cmd --a \\  \n  --b\n"), "cmd --a \\\n--b\n");
        assert_eq!(dedent_text("> cmd --a \\\n  --b\n"), "cmd --a \\\n--b\n");
        assert_eq!(
            dedent_text("cmd --a \\\n  --b\n"),
            "cmd --a \\\n  --b\n",
            "text without a prompt prefix keeps its own indentation"
        );
    }

    #[test]
    fn strips_triangle_prefix_and_preserves_lines_user_example() {
        let input = "▸ Thought for 12s, 2.0k tokens\n  Evaluating Structured Output's Impact\n  結論先行：\n\n  │ 概念上「是的」，結構化輸出（Structured Output）確實是解決狀態判斷與解析問題最直覺的手段；但在目前以「GitHub Copilot\n  │ CLI」為核心的架構下，若全面改用純 JSON 輸出，會帶來新的技術瓶頸與風險。\n  │\n  │ 最推薦的實務做法其實是**「局部結構化（Micro-format / Key-Value）」**，既能享有結構化的高可靠度，又能避開 JSON 轉義與損毀的陷阱。\n\n  以下為您詳細分析優缺點、現實限制，以及最佳的落地架構：\n  ──────\n  ### 一、改用 Structured Output 的明顯好處";
        let expected = "Thought for 12s, 2.0k tokens\nEvaluating Structured Output's Impact\n結論先行：\n\n│ 概念上「是的」，結構化輸出（Structured Output）確實是解決狀態判斷與解析問題最直覺的手段；但在目前以「GitHub Copilot\n│ CLI」為核心的架構下，若全面改用純 JSON 輸出，會帶來新的技術瓶頸與風險。\n│\n│ 最推薦的實務做法其實是**「局部結構化（Micro-format / Key-Value）」**，既能享有結構化的高可靠度，又能避開 JSON 轉義與損毀的陷阱。\n\n以下為您詳細分析優缺點、現實限制，以及最佳的落地架構：\n──────\n### 一、改用 Structured Output 的明顯好處";
        assert_eq!(dedent_text(input), expected);
    }

    #[test]
    fn preserves_blank_lines_as_paragraph_breaks() {
        assert_eq!(
            dedent_text("› 第一段\n  仍在同段\n\n  第二段\n  仍在第二段\n"),
            "第一段仍在同段\n\n第二段仍在第二段\n"
        );
    }

    #[test]
    fn preserves_whitespace_only_blank_lines_as_paragraph_breaks() {
        assert_eq!(
            dedent_text("› 第一段\n  仍在同段\n  \n  第二段\n"),
            "第一段仍在同段\n\n第二段\n"
        );
    }

    #[test]
    fn preserves_crlf_paragraph_breaks_when_unwrapping_prompt() {
        assert_eq!(
            dedent_text("› 第一段\r\n  仍在同段\r\n\r\n  第二段\r\n"),
            "第一段仍在同段\r\n\r\n第二段\r\n"
        );
    }

    #[test]
    fn leaves_malformed_prompt_blocks_unchanged() {
        assert_eq!(
            dedent_text("› 第一行\n不是續行格式\n"),
            "› 第一行\n不是續行格式\n"
        );
    }

    #[test]
    fn keeps_all_blank_input_as_blank() {
        assert_eq!(dedent_text("  \n\t\n"), "\n\n");
    }

    #[test]
    fn keeps_empty_input_empty() {
        assert_eq!(dedent_text(""), "");
    }

    #[test]
    fn rejects_invalid_utf8() {
        assert_eq!(text_from_bytes(vec![0xff]), Err(DedentError::InvalidUtf8));
    }

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    #[test]
    fn derives_language_tag_from_posix_locale() {
        assert_eq!(
            language_tag_from_posix_locale("en_US.UTF-8"),
            Some("en-US".to_string())
        );
        assert_eq!(
            language_tag_from_posix_locale("zh_TW.UTF-8"),
            Some("zh-TW".to_string())
        );
        assert_eq!(
            language_tag_from_posix_locale("ja_JP"),
            Some("ja-JP".to_string())
        );
        assert_eq!(language_tag_from_posix_locale("en"), Some("en".to_string()));
        assert_eq!(
            language_tag_from_posix_locale("de_DE@euro"),
            Some("de-DE".to_string())
        );
        assert_eq!(language_tag_from_posix_locale("C"), None);
        assert_eq!(language_tag_from_posix_locale("C.UTF-8"), None);
        assert_eq!(language_tag_from_posix_locale("POSIX"), None);
        assert_eq!(language_tag_from_posix_locale(""), None);
    }

    #[test]
    fn output_language_prefers_tool_env_over_posix_lang() {
        assert_eq!(
            resolve_output_language(env(&[
                (ENV_OUTPUT_LANGUAGE, "ja"),
                (ENV_POSIX_LANG, "en_US.UTF-8"),
            ])),
            "ja"
        );
        assert_eq!(
            resolve_output_language(env(&[(ENV_POSIX_LANG, "en_US.UTF-8")])),
            "en-US"
        );
        assert_eq!(resolve_output_language(env(&[])), "zh-TW");
        assert_eq!(
            resolve_output_language(env(&[(ENV_OUTPUT_LANGUAGE, ""), (ENV_POSIX_LANG, "C")])),
            "zh-TW"
        );
    }

    #[test]
    fn api_key_prefers_tool_env_and_reports_both_names_when_missing() {
        assert_eq!(
            resolve_api_key(env(&[
                (ENV_GEMINI_API_KEY, "tool-key"),
                (ENV_GEMINI_API_KEY_FALLBACK, "shared-key"),
            ])),
            Ok("tool-key".to_string())
        );
        assert_eq!(
            resolve_api_key(env(&[(ENV_GEMINI_API_KEY_FALLBACK, "shared-key")])),
            Ok("shared-key".to_string())
        );

        let error = resolve_api_key(env(&[])).unwrap_err();
        assert_eq!(error, GeminiError::MissingApiKey);
        let message = error.to_string();
        assert!(message.contains(ENV_GEMINI_API_KEY));
        assert!(message.contains(ENV_GEMINI_API_KEY_FALLBACK));
    }

    #[test]
    fn model_defaults_and_overrides() {
        assert_eq!(resolve_model(env(&[])), "gemini-4-hydrogen");
        assert_eq!(
            resolve_model(env(&[(ENV_GEMINI_MODEL, "gemini-4-pro")])),
            "gemini-4-pro"
        );
    }

    #[test]
    fn system_prompt_source_prefers_inline_over_file() {
        assert_eq!(
            resolve_system_prompt_source(env(&[
                (ENV_SYSTEM_PROMPT, "inline"),
                (ENV_SYSTEM_PROMPT_FILE, "/tmp/prompt.txt"),
            ])),
            SystemPromptSource::Inline("inline".to_string())
        );
        assert_eq!(
            resolve_system_prompt_source(env(&[(ENV_SYSTEM_PROMPT_FILE, "/tmp/prompt.txt")])),
            SystemPromptSource::File("/tmp/prompt.txt".to_string())
        );
        assert_eq!(
            resolve_system_prompt_source(env(&[])),
            SystemPromptSource::BuiltIn
        );
    }

    #[test]
    fn renders_language_placeholder() {
        assert_eq!(
            render_prompt("Describe in {language}. Reply in {language}.", "zh-TW"),
            "Describe in zh-TW. Reply in zh-TW."
        );
        assert_eq!(render_prompt("no placeholder", "zh-TW"), "no placeholder");
    }

    #[test]
    fn timeout_defaults_and_overrides() {
        assert_eq!(resolve_timeout(env(&[])), Duration::from_secs(60));
        assert_eq!(
            resolve_timeout(env(&[(ENV_TIMEOUT_SECS, "120")])),
            Duration::from_secs(120)
        );
        assert_eq!(
            resolve_timeout(env(&[(ENV_TIMEOUT_SECS, "not-a-number")])),
            Duration::from_secs(60)
        );
        assert_eq!(
            resolve_timeout(env(&[(ENV_TIMEOUT_SECS, "0")])),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn settings_read_prompt_file_and_surface_read_errors() {
        let settings = resolve_gemini_settings(
            env(&[
                (ENV_GEMINI_API_KEY, "key"),
                (ENV_SYSTEM_PROMPT_FILE, "/tmp/prompt.txt"),
            ]),
            |path| {
                assert_eq!(path, "/tmp/prompt.txt");
                Ok("from file in {language}".to_string())
            },
        )
        .unwrap();
        assert_eq!(settings.system_prompt, "from file in zh-TW");
        assert!(settings.user_instruction.contains("zh-TW"));

        let error = resolve_gemini_settings(
            env(&[
                (ENV_GEMINI_API_KEY, "key"),
                (ENV_SYSTEM_PROMPT_FILE, "/tmp/prompt.txt"),
            ]),
            |_| Err("permission denied".to_string()),
        )
        .unwrap_err();
        assert_eq!(
            error,
            GeminiError::PromptFileUnreadable {
                path: "/tmp/prompt.txt".to_string(),
                reason: "permission denied".to_string(),
            }
        );
    }

    #[test]
    fn builds_generate_content_request_with_escaped_prompts() {
        let image = ClipboardImage {
            mime_type: "image/png",
            data: vec![0x89, b'P', b'N', b'G'],
        };
        let body = build_generate_content_request(
            "系統 \"prompt\"\nwith newline",
            "instruction 中文",
            &image,
        );

        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["system_instruction"]["parts"][0]["text"],
            "系統 \"prompt\"\nwith newline"
        );
        let parts = &value["contents"][0]["parts"];
        assert_eq!(parts[0]["inline_data"]["mime_type"], "image/png");
        let encoded = parts[0]["inline_data"]["data"].as_str().unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            image.data
        );
        assert_eq!(parts[1]["text"], "instruction 中文");
    }

    #[test]
    fn extracts_text_from_response_variants() {
        assert_eq!(
            extract_text_from_response(
                r#"{"candidates":[{"content":{"parts":[{"text":"hello"}]}}]}"#
            ),
            Ok("hello".to_string())
        );
        assert_eq!(
            extract_text_from_response(
                r#"{"candidates":[{"content":{"parts":[{"text":"a"},{"text":"b"}]}}]}"#
            ),
            Ok("ab".to_string())
        );
        assert_eq!(
            extract_text_from_response(r#"{"error":{"code":429,"message":"quota exceeded"}}"#),
            Err(GeminiError::Api {
                status: 429,
                message: "quota exceeded".to_string(),
            })
        );
        assert_eq!(
            extract_text_from_response(r#"{"candidates":[]}"#),
            Err(GeminiError::EmptyResponse { block_reason: None })
        );
        assert_eq!(
            extract_text_from_response(r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#),
            Err(GeminiError::EmptyResponse {
                block_reason: Some("SAFETY".to_string()),
            })
        );
        assert_eq!(
            extract_text_from_response("not json"),
            Err(GeminiError::InvalidResponse)
        );
    }

    #[test]
    fn checks_image_size_against_request_limit() {
        assert_eq!(check_image_size(1024, 1024), Ok(()));
        let error = check_image_size(GEMINI_MAX_REQUEST_BYTES, 0).unwrap_err();
        assert!(matches!(error, GeminiError::ImageTooLarge { .. }));
        assert!(error.to_string().contains("too large"));
    }

    #[test]
    fn parses_osascript_image_data() {
        assert_eq!(
            parse_osascript_image_data("«data PNGf89504E47»\n"),
            Some(vec![0x89, 0x50, 0x4E, 0x47])
        );
        assert_eq!(
            parse_osascript_image_data("«data PNGf89504e47»"),
            Some(vec![0x89, 0x50, 0x4E, 0x47])
        );
        assert_eq!(parse_osascript_image_data("«data TIFF89504E47»"), None);
        assert_eq!(parse_osascript_image_data("«data PNGf895»"), None);
        assert_eq!(parse_osascript_image_data("«data PNGfZZ»"), None);
        assert_eq!(parse_osascript_image_data("«data PNGf»"), None);
        assert_eq!(parse_osascript_image_data("plain text"), None);
    }

    #[test]
    fn escapes_applescript_string_literals() {
        assert_eq!(
            applescript_string_literal(r#"say "hi" \ bye"#),
            r#""say \"hi\" \\ bye""#
        );
        assert_eq!(
            applescript_string_literal("line1\nline2"),
            "\"line1 line2\""
        );
        assert_eq!(applescript_string_literal("中文訊息"), "\"中文訊息\"");
    }

    #[test]
    fn formats_log_lines_on_a_single_line() {
        assert_eq!(
            format_log_line("2026-08-25T01:02:03Z", "error", "boom\nsecond"),
            "2026-08-25T01:02:03Z [error] boom second\n"
        );
    }

    #[test]
    fn tails_the_last_lines_oldest_first() {
        assert_eq!(tail_lines("a\nb\nc\nd\n", 2), "c\nd\n");
        assert_eq!(tail_lines("a\nb\n", 10), "a\nb\n");
    }

    #[test]
    fn tail_handles_crlf_blank_lines_and_missing_trailing_newline() {
        assert_eq!(tail_lines("a\r\n\r\nb\r\nc", 2), "b\nc\n");
        assert_eq!(tail_lines("", 5), "");
        assert_eq!(tail_lines("a\nb\n", 0), "");
    }

    #[test]
    fn formats_unix_timestamps_as_utc() {
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_timestamp(1_756_080_000), "2025-08-25T00:00:00Z");
        assert_eq!(format_timestamp(951_827_696), "2000-02-29T12:34:56Z");
    }

    #[test]
    fn log_path_env_override_wins() {
        assert_eq!(
            resolve_log_path(
                env(&[(ENV_LOG_FILE, "/tmp/custom.log")]),
                Some(PathBuf::from("/default.log")),
            ),
            Some(PathBuf::from("/tmp/custom.log"))
        );
        assert_eq!(
            resolve_log_path(env(&[]), Some(PathBuf::from("/default.log"))),
            Some(PathBuf::from("/default.log"))
        );
        assert_eq!(resolve_log_path(env(&[]), None), None);
    }

    #[test]
    fn only_missing_key_and_missing_image_are_silent() {
        assert!(is_silent_error(&GeminiError::MissingApiKey));
        assert!(is_silent_error(&GeminiError::NoImage));
        assert!(!is_silent_error(&GeminiError::InvalidResponse));
        assert!(!is_silent_error(&GeminiError::Api {
            status: 500,
            message: "boom".to_string(),
        }));
    }

    #[cfg(windows)]
    #[test]
    fn converts_bmp_to_png() {
        let mut bmp = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(2, 2, |x, y| {
            image::Rgb([(x * 255) as u8, (y * 255) as u8, 128])
        }))
        .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
        .unwrap();

        let png = bmp_to_png(&bmp).unwrap();
        assert_eq!(&png[..8], &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!(
            decoded.to_rgb8().get_pixel(1, 1),
            &image::Rgb([255, 255, 128])
        );

        assert!(bmp_to_png(b"not a bmp").is_err());
    }

    // Tests named `markdown_fix_*` run markdown-fixer's `fix_document`; their
    // expected text was produced by the reference markdown-fixer.mjs with
    // `ignoreRules: ['MDX002', 'MDX003']`.

    #[test]
    fn markdown_fix_normalizes_dedented_markdown() {
        let outcome = normalize_text(
            "  #標題\n\n  **重點：**說明\n  - 項目一\n  * 項目二\n",
            true,
        );
        assert_eq!(
            outcome,
            NormalizeOutcome {
                // MDX031 在 markdown-fixer 0.1（oracle v1.1.0）改為只報告：換項目符號會
                // 把 CommonMark 的兩個清單合併成一個，所以 `* 項目二` 維持原樣。
                text: "# 標題\n\n**重點**：說明\n- 項目一\n* 項目二\n".to_string(),
                markdown_detected: true,
                signals: vec!["list", "emphasis", "syntax-error"],
                markdown_fixed: true,
                refused: false,
                cjk_fixed: false,
            }
        );
    }

    #[test]
    fn markdown_fix_normalizes_prompt_unwrapped_markdown() {
        let input = "› ## 標題\n\n  - 項目一\n  - 項目二\n\n  **說明：**內容";
        assert_eq!(
            dedent_text(input),
            "## 標題\n\n- 項目一\n- 項目二\n\n**說明：**內容"
        );
        let outcome = normalize_text(input, true);
        assert!(outcome.markdown_detected);
        assert_eq!(
            outcome.text,
            "## 標題\n\n- 項目一\n- 項目二\n\n**說明**：內容"
        );
    }

    #[test]
    fn markdown_fix_short_ai_snippets() {
        assert_eq!(
            normalize_text("**優點：**速度快\n**缺點：**很慢", true).text,
            "**優點**：速度快\n**缺點**：很慢"
        );
    }

    #[test]
    fn markdown_fix_adds_blank_line_between_heading_and_list() {
        let input = "\
# 本使用的來源貼上內容，轉換會在這台裝置上完成。
1. 使用 `⌘+C` 複製富文本內容
2. 在這個頁面使用 `⌘+V` 貼上";
        let outcome = normalize_text(input, true);
        assert!(outcome.markdown_detected);
        assert!(outcome.markdown_fixed);
        assert_eq!(
            outcome.text,
            "\
# 本使用的來源貼上內容，轉換會在這台裝置上完成。

1. 使用 `⌘+C` 複製富文本內容
2. 在這個頁面使用 `⌘+V` 貼上"
        );
    }

    #[test]
    fn markdown_fix_repairs_quote_wrapped_emphasis() {
        // `**「X」**` 的成對全形引號會讓 CommonMark 無法配對強調；markdown-fixer
        // （oracle v1.2.0 起）把兩個引號移到 `**` 外，`「**X**」` 才會正常顯示粗體。
        // MDX091（oracle v1.5.0 起，本專案預設啟用）再依 CJK 排版規則，把成對全形
        // 圓括號換成 ASCII 括號。期望值由 reference markdown-fixer.mjs 1.5.0 產生。
        let input = "如果您的 Microsoft 帳戶啟用了**「無密碼帳戶」**，請先為帳戶建立密碼：\n1. 前往 [account.microsoft.com/security](https://account.microsoft.com/security) 並登入。\n2. 在「**證明您身分的方式**」（或「**其他安全性選項**」）下方，檢查「**無密碼帳戶 (Passwordless account)**」是否為開啟。若是開啟狀態，請將其**關閉**並設定一組 Microsoft 帳戶密碼。\n";
        let outcome = normalize_text(input, true);
        assert!(outcome.markdown_detected);
        assert!(outcome.markdown_fixed);
        assert!(!outcome.refused);
        assert_eq!(
            outcome.text,
            "如果您的 Microsoft 帳戶啟用了「**無密碼帳戶**」，請先為帳戶建立密碼：\n1. 前往 [account.microsoft.com/security](https://account.microsoft.com/security) 並登入。\n2. 在「**證明您身分的方式**」(或「**其他安全性選項**」) 下方，檢查「**無密碼帳戶 (Passwordless account)**」是否為開啟。若是開啟狀態，請將其**關閉**並設定一組 Microsoft 帳戶密碼。\n"
        );
        // 單邊引號與跨行的形狀仍然只報告，不改寫。
        let one_sided = "這是**「引號**文字\n第二行\n";
        assert_eq!(normalize_text(one_sided, true).text, one_sided);
    }

    #[test]
    fn markdown_fix_applies_cjk_typography() {
        // MDX091（oracle v1.5.0 起，本專案預設啟用）會在漢字與英數字之間補上空白，
        // 並把成對的全形圓括號換成 ASCII 括號。期望值由 reference
        // markdown-fixer.mjs 1.5.0（`cjkTypography: true`）產生。
        let input =
            "# 標題\n\n用cargo建置（release），支援macOS與Windows。\n\n- 項目一\n- 項目二\n";
        assert_eq!(
            normalize_text(input, true).text,
            "# 標題\n\n用 cargo 建置 (release)，支援 macOS 與 Windows。\n\n- 項目一\n- 項目二\n"
        );
        // 行內 code 內的括號與間距不改寫。
        let inline_code = "# 標題\n\n函式 `foo（x）` 保持不動\n\n- 項目一\n- 項目二\n";
        assert_eq!(normalize_text(inline_code, true).text, inline_code);
    }

    #[test]
    fn cjk_typography_applies_to_plain_prose() {
        // 一般中文段落不會被判定為 Markdown，但仍套用 CJK 排版（MDX091）。
        // 期望值由 reference markdown-fixer.mjs 1.5.0（`cjkTypography: true`）產生。
        let input = "macOS 和 Apple 各平台上的系統常駐服務（daemon）；它同時實作 mDNS（Multicast DNS） 與 DNS-SD（DNS Service Discovery） 這兩個協定，而這兩者合起來，就是 Bonjour 的技術基礎。";
        let outcome = normalize_text(input, true);
        assert!(!outcome.markdown_detected);
        assert!(!outcome.markdown_fixed);
        assert!(outcome.cjk_fixed);
        assert_eq!(
            outcome.text,
            "macOS 和 Apple 各平台上的系統常駐服務 (daemon)；它同時實作 mDNS (Multicast DNS) 與 DNS-SD (DNS Service Discovery) 這兩個協定，而這兩者合起來，就是 Bonjour 的技術基礎。"
        );
        // 原本已用半角括號的句子只補空白。
        assert_eq!(
            normalize_text("系統常駐服務(daemon)，請參考。", true).text,
            "系統常駐服務 (daemon)，請參考。"
        );
        // `--no-markdown` 是總開關，連 CJK 排版也一併關閉。
        assert_eq!(normalize_text(input, false).text, input);
    }

    #[test]
    fn cjk_typography_skips_machine_formats() {
        // 程式碼、log、diff、JSON、YAML、XML 與指令都不套用 CJK 排版。
        let inputs = [
            "fn main() {\n    println!(\"中文（測試）\");\n}",
            "def f(x):\n    return {\"中文（測試）\": x}",
            "2026-12-01T00:56:02Z [info] 中文（測試）完成",
            "{\n  \"name\": \"中文（測試）\",\n  \"ok\": true\n}",
            "name: 中文（測試）\nversion: 1\nok: true",
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-中文（測試）\n+中文(測試)",
            "<note>\n  <body>中文（測試）</body>\n</note>",
            "git commit -m \"中文（測試）\" --no-verify",
            "```\n中文（測試）\n```",
        ];
        for input in inputs {
            let outcome = normalize_text(input, true);
            assert!(!outcome.cjk_fixed, "{input:?} -> {:?}", outcome.text);
            assert_eq!(outcome.text, dedent_text(input), "{input:?}");
        }
    }

    #[test]
    fn markdown_fix_refusal_falls_back_to_dedented_text() {
        let input = "  # Title\n\n  - a\n  - b\n\n  <!-- todo\n";
        let outcome = normalize_text(input, true);
        assert!(outcome.markdown_detected);
        assert!(outcome.refused);
        assert!(!outcome.markdown_fixed);
        assert_eq!(outcome.text, dedent_text(input));
    }

    #[test]
    fn markdown_fix_preserves_trailing_newline_behavior() {
        // A single line loses its trailing newlines, exactly like dedent_text.
        assert_eq!(
            normalize_text("**標籤：**內容\n\n", true).text,
            "**標籤**：內容"
        );
        // Multiple lines keep every trailing newline, even blank ones that
        // markdown-fixer would otherwise collapse.
        assert_eq!(
            normalize_text("# 標題\n\n\n\n- 項目一\n- 項目二\n\n\n", true).text,
            "# 標題\n\n- 項目一\n- 項目二\n\n\n"
        );
        // A missing final newline stays missing (MDX003 is disabled).
        assert_eq!(
            normalize_text("# 標題\n\n\n- 項目一\n- 項目二", true).text,
            "# 標題\n\n- 項目一\n- 項目二"
        );
    }

    #[test]
    fn markdown_fix_preserves_crlf_line_endings() {
        assert_eq!(
            normalize_text("# 標題\r\n\r\n\r\n- 項目一\r\n* 項目二\r\n", true).text,
            "# 標題\r\n\r\n- 項目一\r\n* 項目二\r\n"
        );
    }

    #[test]
    fn normalize_leaves_code_and_logs_untouched() {
        let inputs = [
            "    import os\n\n\n\n    def main():\n        pass\n",
            "#!/bin/sh\n# Title\n\n\n\n- a\n- b\n",
            "# Install\nnpm install\n\n\n# Build\nnpm run build\n",
            "2026-11-05 10:00:00 INFO a\n\n\n2026-11-05 10:00:01 WARN b\n",
            "name: CI\non:\n  push:\n\n\njobs:\n  build:\n    runs-on: ubuntu-latest\n",
            "{\n  \"text\": \"# a\\n- b\"\n}\n",
            "fn main() {\n    // # Not a heading\n\n\n    println!(\"**x**\");\n}\n",
        ];
        for input in inputs {
            let outcome = normalize_text(input, true);
            assert!(!outcome.markdown_detected, "{input:?} {outcome:?}");
            assert!(!outcome.markdown_fixed && !outcome.refused);
            assert_eq!(outcome.text, dedent_text(input), "{input:?}");
        }
    }

    #[test]
    fn normalize_without_markdown_only_dedents() {
        let input = "  #標題\n\n  **重點：**說明\n  - 項目一\n  * 項目二\n";
        assert_eq!(
            normalize_text(input, false),
            NormalizeOutcome {
                text: dedent_text(input),
                markdown_detected: false,
                signals: Vec::new(),
                markdown_fixed: false,
                refused: false,
                cjk_fixed: false,
            }
        );
    }

    // Every input used by the dedent tests above. Text that is not detected as
    // Markdown must come out of `normalize_text` byte-identical to `dedent_text`.
    const EXISTING_DEDENT_INPUTS: &[&str] = &[
        "    alpha\n      beta\n",
        "    alpha\n\n      beta\n",
        "    alpha\n  \n      beta\n",
        "alpha\n  beta\n",
        "  alpha  \n    beta\t \n",
        "alpha  \n  beta\t\n",
        "\t alpha\n\t\tbeta\n",
        "  alpha\n    beta",
        "生成摘要\n",
        "  生成摘要\r\n\r\n",
        "› 生成摘要\n",
        "第一行\n第二行\n\n",
        "  alpha  \r\n    beta\t\r\n",
        "❯ Rewrite everything in Rust. I need cross-platform of the repo\n  scanner. Use cargo-dist to package all available platforms.",
        "    ❯ alpha\n      beta\n",
        "› 我想要分析整個專案 src/ 的原始碼結構與系統架構、資料庫結構(if any)、專案詞彙表(統一名詞解釋)、技術棧、共用模組、主要流程與維護注意事項，請幫我制定一套詳盡的分\n  析計畫，幫助我快速理解本專案。請設計給一位資深工程師可以輕鬆理解的分析報告。請建立多份 Markdown 文件，方便我快速理解架構。相關圖表要參考 $design-doc-mermaid\n  技能進行繪製。",
        "> Hello 123\n  I'm Will.\n",
        "› 中文\n  測試\n",
        "› alpha\n  beta\n",
        "› Mermaid\n  技能\n",
        "❯\u{00A0}我需要在「系統管理」頁面加入 Tab 分類，方便切換與操作。\n\u{00A0}\u{00A0}系統管理打開後，網址列應該要有 deep linking 能力。\n",
        "›\u{00A0}alpha\n  beta\n",
        "›\u{3000}中文\n\u{00A0}\u{00A0}測試\n",
        ">\u{00A0}Hello 123\n\u{00A0}\u{00A0}I'm Will.\n",
        "❯ 我需要在「系統管理」頁面加入 Tab 分類，將不同的管理功能，區分成不同的群組，方便切換與操作。\n  系統管理打開後，網址列應該要有 deep linking 能力。切換到不同 Tab 應該也要有 deep linking 能力。\n",
        "❯ First sentence.\n  Second line\n",
        "› 第一行（完成。）\n  第二行\n",
        "› 第一行，\n  第二行\n",
        "› first,\n  second\n",
        "› 第一行（備註，）\n  第二行\n",
        "› 清單\n  1. 第一項\n  2. 第二項\n",
        "› items\n  - alpha\n  * beta\n",
        "› items\n  1) alpha\n",
        "› 共\n  100 元\n",
        "› 版本\n  1.2.3 已釋出\n",
        "› use\n  --flag here\n",
        "› 說明：\n  內容\n",
        "› note:\n  content\n",
        "› set `KEY:\n  value` now.\n",
        "› 設定 `KEY。\n  1. 不是清單`\n",
        "❯ cmd --a \\  \n  --b\n",
        "> cmd --a \\\n  --b\n",
        "cmd --a \\\n  --b\n",
        "› 第一段\n  仍在同段\n\n  第二段\n  仍在第二段\n",
        "› 第一段\n  仍在同段\n  \n  第二段\n",
        "› 第一段\r\n  仍在同段\r\n\r\n  第二段\r\n",
        "› 第一行\n不是續行格式\n",
        "  \n\t\n",
        "",
        "• 我補充一下這次實驗的需求：在我目前的使用環境中，按 Shift 無法在唯音內切換中文與英數，所以我採取的方式是，在偵測到連續誤鍵後，保留並送出原始英數字元，\n  再直接切換至系統的 ABC 輸入來源，讓後續按鍵由 ABC 處理。\n\n  因此，我想達成的行為與留在唯音內持續中英混輸有所不同。不過，這與你提到的程式碼應如何整合是兩個層面的問題。即使最終行為是切換系統輸入來源，前面的判斷\n  與按鍵保留邏輯，仍應評估如何整合至 Typewriter_MixedAlphanumerical.swift；這部分我原先沒有充分考慮。\n\n  目前選用 ABC 是依照我自己的使用習慣。若要納入正式功能，切換目標也應考慮使用者實際使用的英文鍵盤配置，不宜固定假設為 ABC。",
        "❯ 我希望調整一下「歷史紀錄」頁面的功能：\n  1. 我希望重新轉錄時，可以選取目前所有的提示詞，讓使用者有機會可以變更為其他的提示詞設定來重新轉錄。你可以開啟一個新的彈窗讓使用者選\n  擇，要讓轉錄完成後才能回到原本的「歷史轉錄」視窗。\n  2. 聲音重播的播放器，在播放的時候，進度條左側的 `00:00` 時間應該要跟著變動，現在都固定為 `00:00` 是不正確的。\n\n  還有「編輯提示詞」有個 Bug 要修：\n  1. 我在「AI 校正」的「啟用結構化輸出」勾選，套用寫入，提示詞檔案也有看到寫入 `ZEROTYPE_ENABLE_STRUCTURED_OUTPUT:\n  true`，但是我關閉「編輯提示詞」後重開，我從UI上面還是會看到這個「啟用結構化輸出」沒有勾選！\n",
        "❯ mcode provider add --name LLMShare --base-url https://llm-share.duotify.com/v1 \\\n  --api-format openai-responses --model deepseek-v4.1-flash \\\n  --api-key-env MCODE_PROVIDER_API_KEY --use",
        "▸ Thought for 12s, 2.0k tokens\n  Evaluating Structured Output's Impact\n  結論先行：\n\n  │ 概念上「是的」，結構化輸出（Structured Output）確實是解決狀態判斷與解析問題最直覺的手段；但在目前以「GitHub Copilot\n  │ CLI」為核心的架構下，若全面改用純 JSON 輸出，會帶來新的技術瓶頸與風險。\n  │\n  │ 最推薦的實務做法其實是**「局部結構化（Micro-format / Key-Value）」**，既能享有結構化的高可靠度，又能避開 JSON 轉義與損毀的陷阱。\n\n  以下為您詳細分析優缺點、現實限制，以及最佳的落地架構：\n  ──────\n  ### 一、改用 Structured Output 的明顯好處",
    ];

    // Existing inputs that really are Markdown (AI chat output with a heading
    // and bold text) and are therefore normalized on the Markdown path.
    const EXISTING_MARKDOWN_INPUT_PREFIXES: &[&str] = &["▸ Thought for 12s"];

    #[test]
    fn normalize_changes_non_markdown_output_only_by_cjk_spacing() {
        for input in EXISTING_DEDENT_INPUTS {
            if EXISTING_MARKDOWN_INPUT_PREFIXES
                .iter()
                .any(|prefix| input.starts_with(prefix))
            {
                // markdown-fixer separates the heading from the rule above it,
                // moves the paired full-width quotes outside the emphasis
                // CommonMark cannot pair, and (MDX091) rewrites paired
                // full-width parentheses as ASCII ones. The expected text was
                // produced by the reference markdown-fixer.mjs 1.5.0 with
                // `ignoreRules: ['MDX002', 'MDX003']` and `cjkTypography: true`.
                let outcome = normalize_text(input, true);
                assert!(outcome.markdown_detected && !outcome.refused, "{outcome:?}");
                assert_eq!(
                    outcome.text,
                    dedent_text(input)
                        .replace("──────\n###", "──────\n\n###")
                        .replace(
                            "**「局部結構化（Micro-format / Key-Value）」**",
                            "「**局部結構化 (Micro-format / Key-Value)**」",
                        )
                        .replace(
                            "結構化輸出（Structured Output）確實",
                            "結構化輸出 (Structured Output) 確實",
                        )
                );
                continue;
            }
            let outcome = normalize_text(input, true);
            assert!(
                !outcome.markdown_detected,
                "unexpectedly detected as Markdown: {input:?} {:?}",
                outcome.signals
            );
            assert!(!outcome.markdown_fixed, "{input:?}");
            let dedented = dedent_text(input);
            if outcome.cjk_fixed {
                // Prose may only gain ASCII spacing / ASCII parentheses.
                assert_ne!(outcome.text, dedented, "{input:?}");
                assert!(
                    only_cjk_spacing_changed(&dedented, &outcome.text),
                    "non-CJK change for {input:?}: {:?}",
                    outcome.text
                );
            } else {
                assert_eq!(outcome.text, dedented, "{input:?}");
            }
            // `--no-markdown` is the master switch and must stay byte-identical.
            assert_eq!(normalize_text(input, false).text, dedented, "{input:?}");
        }
    }

    #[test]
    fn paste_settings_default_to_pasting_immediately() {
        let settings = resolve_paste_settings(|_| None, PasteCliOverrides::default()).unwrap();
        assert_eq!(
            settings,
            PasteSettings {
                no_paste: false,
                delay: Duration::ZERO,
                markdown: true,
            }
        );
    }

    #[test]
    fn paste_settings_read_environment() {
        let env = |name: &str| match name {
            "DEDENT_PASTE_NO_PASTE" => Some("YES".to_string()),
            "DEDENT_PASTE_PASTE_DELAY_MS" => Some(" 250 ".to_string()),
            _ => None,
        };
        let settings = resolve_paste_settings(env, PasteCliOverrides::default()).unwrap();
        assert!(settings.no_paste);
        assert_eq!(settings.delay, Duration::from_millis(250));

        for falsy in ["0", "false", "no", "off", "", "   "] {
            let env = |name: &str| (name == "DEDENT_PASTE_NO_PASTE").then(|| falsy.to_string());
            assert!(
                !resolve_paste_settings(env, PasteCliOverrides::default())
                    .unwrap()
                    .no_paste,
                "{falsy:?} should not enable no-paste"
            );
        }
    }

    #[test]
    fn paste_settings_cli_overrides_environment() {
        let env = |name: &str| match name {
            "DEDENT_PASTE_PASTE_DELAY_MS" => Some("999".to_string()),
            _ => None,
        };
        let settings = resolve_paste_settings(
            env,
            PasteCliOverrides {
                no_paste: true,
                delay_ms: Some(40),
                no_markdown: false,
            },
        )
        .unwrap();
        assert!(settings.no_paste);
        assert_eq!(settings.delay, Duration::from_millis(40));
    }

    #[test]
    fn markdown_setting_defaults_on_and_reads_environment() {
        let enabled = |env: &dyn Fn(&str) -> Option<String>, no_markdown: bool| {
            resolve_paste_settings(
                env,
                PasteCliOverrides {
                    no_markdown,
                    ..PasteCliOverrides::default()
                },
            )
            .unwrap()
            .markdown
        };

        assert!(enabled(&|_| None, false));
        for falsy in ["0", "false", "FALSE", "off", " Off ", "no"] {
            let env = |name: &str| (name == "DEDENT_PASTE_MARKDOWN").then(|| falsy.to_string());
            assert!(!enabled(&env, false), "{falsy:?} should disable Markdown");
        }
        for other in ["1", "true", "on", "", "  ", "maybe"] {
            let env = |name: &str| (name == "DEDENT_PASTE_MARKDOWN").then(|| other.to_string());
            assert!(enabled(&env, false), "{other:?} should keep Markdown on");
        }
    }

    #[test]
    fn no_markdown_flag_overrides_environment() {
        let env = |name: &str| (name == "DEDENT_PASTE_MARKDOWN").then(|| "1".to_string());
        let settings = resolve_paste_settings(
            env,
            PasteCliOverrides {
                no_markdown: true,
                ..PasteCliOverrides::default()
            },
        )
        .unwrap();
        assert!(!settings.markdown);
    }

    #[test]
    fn paste_settings_reject_invalid_delay() {
        let env = |name: &str| (name == "DEDENT_PASTE_PASTE_DELAY_MS").then(|| "abc".to_string());
        let error = resolve_paste_settings(env, PasteCliOverrides::default()).unwrap_err();
        assert!(error.contains("DEDENT_PASTE_PASTE_DELAY_MS"));
        assert!(error.contains("abc"));

        let env = |name: &str| (name == "DEDENT_PASTE_PASTE_DELAY_MS").then(|| "-5".to_string());
        assert!(resolve_paste_settings(env, PasteCliOverrides::default()).is_err());
    }
}
