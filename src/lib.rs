//! Web Fetch skill — fetches a URL and extracts readable content as text or markdown.
//!
//! Implements a lightweight HTML-to-text/markdown converter suitable for WASM,
//! without heavy parsing dependencies.

use serde::Deserialize;

// ---------------------------------------------------------------------------
// Host API imports
// ---------------------------------------------------------------------------

#[cfg(not(test))]
#[link(wasm_import_module = "host_api_v1")]
extern "C" {
    #[link_name = "log"]
    fn host_log(level: u32, msg_ptr: *const u8, msg_len: u32);
    #[link_name = "get_input"]
    fn host_get_input() -> u32;
    #[link_name = "set_output"]
    fn host_set_output(text_ptr: *const u8, text_len: u32);
    #[link_name = "http_request"]
    fn host_http_request(
        method_ptr: *const u8,
        method_len: u32,
        url_ptr: *const u8,
        url_len: u32,
        headers_ptr: *const u8,
        headers_len: u32,
        body_ptr: *const u8,
        body_len: u32,
    ) -> u32;
}

#[cfg(not(test))]
const MAX_HOST_STRING_LEN: usize = 1_048_576; // 1 MiB

/// Read a null-terminated string from WASM linear memory.
///
/// # Safety
/// `ptr` must point to valid WASM linear memory containing a null-terminated string.
#[cfg(not(test))]
unsafe fn read_host_string(ptr: u32) -> String {
    if ptr == 0 {
        return String::new();
    }
    let slice = core::slice::from_raw_parts(ptr as *const u8, MAX_HOST_STRING_LEN);
    let len = slice
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(MAX_HOST_STRING_LEN);
    String::from_utf8_lossy(&slice[..len]).to_string()
}

// ---------------------------------------------------------------------------
// Wrapper helpers (only compiled for WASM target)
// ---------------------------------------------------------------------------

#[cfg(not(test))]
fn log(level: u32, message: &str) {
    unsafe {
        host_log(level, message.as_ptr(), message.len() as u32);
    }
}

#[cfg(not(test))]
fn get_input() -> String {
    unsafe {
        let ptr = host_get_input();
        read_host_string(ptr)
    }
}

#[cfg(not(test))]
fn set_output(text: &str) {
    unsafe {
        host_set_output(text.as_ptr(), text.len() as u32);
    }
}

#[cfg(not(test))]
fn http_get(url: &str) -> Result<String, String> {
    let method = "GET";
    let headers = "";
    let body = "";
    unsafe {
        let ptr = host_http_request(
            method.as_ptr(),
            method.len() as u32,
            url.as_ptr(),
            url.len() as u32,
            headers.as_ptr(),
            headers.len() as u32,
            body.as_ptr(),
            body.len() as u32,
        );
        let response = read_host_string(ptr);
        if response.is_empty() {
            Err("Empty response from host".to_string())
        } else {
            Ok(response)
        }
    }
}

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct FetchInput {
    url: String,
    #[serde(default = "default_max_chars")]
    max_chars: usize,
    #[serde(default = "default_extract_mode")]
    extract_mode: String,
}

fn default_max_chars() -> usize {
    5000
}

fn default_extract_mode() -> String {
    "markdown".to_string()
}

// ---------------------------------------------------------------------------
// HTML processing
// ---------------------------------------------------------------------------

/// Modes for the HTML converter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtractMode {
    Markdown,
    Text,
}

impl ExtractMode {
    fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "text" => ExtractMode::Text,
            _ => ExtractMode::Markdown,
        }
    }
}

/// Tags whose **entire content** (including children) should be removed.
const REMOVE_BLOCKS: &[&str] = &[
    "script", "style", "nav", "footer", "header", "noscript", "svg",
];

/// Check if `tag_lower` is a block-removal tag.
fn is_remove_block(tag_lower: &str) -> bool {
    REMOVE_BLOCKS.contains(&tag_lower)
}

/// Lightweight HTML → text/markdown converter.
///
/// The parser is intentionally simple: it walks character-by-character, tracks
/// open tags via a small stack, and emits converted output. It handles the
/// common patterns found on real web pages without requiring a full DOM.
#[allow(unused_assignments)]
fn html_to_content(html: &str, mode: ExtractMode) -> String {
    let mut out = String::with_capacity(html.len() / 3);

    // Stack of tags we are "inside" that should suppress output.
    let mut suppress_depth: usize = 0;
    let mut suppress_tag: Option<String> = None;

    let chars: Vec<char> = html.chars().collect();
    let len = chars.len();
    let mut i: usize = 0;

    // Track whether we just emitted a newline to avoid excessive blank lines.
    let mut last_was_newline = true;

    // Helper: emit a newline if we haven't just emitted one.
    macro_rules! ensure_newline {
        () => {
            if !last_was_newline && !out.is_empty() {
                out.push('\n');
                last_was_newline = true;
            }
        };
    }

    while i < len {
        // ----- HTML comment -----
        if i + 3 < len
            && chars[i] == '<'
            && chars[i + 1] == '!'
            && chars[i + 2] == '-'
            && chars[i + 3] == '-'
        {
            // skip to -->
            if let Some(end) = find_substr(&chars, i + 4, "-->") {
                i = end + 3;
            } else {
                i = len;
            }
            continue;
        }

        // ----- Tag -----
        if chars[i] == '<' {
            if let Some((tag_name, attrs, is_closing, is_self_closing, end_pos)) =
                parse_tag(&chars, i)
            {
                let tag_lower = tag_name.to_lowercase();
                i = end_pos;

                // Handle suppression for remove-block tags.
                if is_remove_block(&tag_lower) {
                    if is_closing {
                        if suppress_tag.as_deref() == Some(tag_lower.as_str()) {
                            suppress_depth = suppress_depth.saturating_sub(1);
                            if suppress_depth == 0 {
                                suppress_tag = None;
                            }
                        }
                    } else if !is_self_closing {
                        if suppress_tag.is_none() {
                            suppress_tag = Some(tag_lower.clone());
                        }
                        if suppress_tag.as_deref() == Some(tag_lower.as_str()) {
                            suppress_depth += 1;
                        }
                    }
                    continue;
                }

                // If suppressed, skip everything.
                if suppress_depth > 0 {
                    continue;
                }

                // ----- Convert specific tags -----
                match tag_lower.as_str() {
                    "br" => {
                        out.push('\n');
                        last_was_newline = true;
                    }
                    "p" | "div" | "section" | "article" | "main" | "blockquote" | "tr"
                    | "table" => {
                        ensure_newline!();
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        if is_closing {
                            ensure_newline!();
                        } else if mode == ExtractMode::Markdown {
                            ensure_newline!();
                            let level = tag_lower.as_bytes()[1] - b'0';
                            for _ in 0..level {
                                out.push('#');
                            }
                            out.push(' ');
                            last_was_newline = false;
                        } else {
                            ensure_newline!();
                        }
                    }
                    "li" => {
                        if !is_closing {
                            ensure_newline!();
                            if mode == ExtractMode::Markdown {
                                out.push_str("- ");
                            }
                            last_was_newline = false;
                        }
                    }
                    "ul" | "ol" => {
                        ensure_newline!();
                    }
                    "a" => {
                        if mode == ExtractMode::Markdown && !is_closing && !is_self_closing {
                            if let Some(href) = extract_attr(&attrs, "href") {
                                // Collect link text until </a>
                                let (link_text, new_i) = collect_until_close(&chars, i, "a");
                                i = new_i;
                                let trimmed = link_text.trim();
                                if !trimmed.is_empty() {
                                    out.push('[');
                                    out.push_str(trimmed);
                                    out.push_str("](");
                                    out.push_str(&href);
                                    out.push(')');
                                    last_was_newline = false;
                                }
                                continue;
                            }
                        }
                        // text mode: just let the inner text flow through
                    }
                    "b" | "strong" => {
                        if mode == ExtractMode::Markdown {
                            out.push_str("**");
                            last_was_newline = false;
                        }
                    }
                    "i" | "em" => {
                        if mode == ExtractMode::Markdown {
                            out.push('*');
                            last_was_newline = false;
                        }
                    }
                    "hr" => {
                        if mode == ExtractMode::Markdown {
                            ensure_newline!();
                            out.push_str("---\n");
                            last_was_newline = true;
                        } else {
                            ensure_newline!();
                        }
                    }
                    "img" => {
                        if mode == ExtractMode::Markdown {
                            if let Some(alt) = extract_attr(&attrs, "alt") {
                                if !alt.is_empty() {
                                    let src = extract_attr(&attrs, "src").unwrap_or_default();
                                    out.push_str("![");
                                    out.push_str(&alt);
                                    out.push_str("](");
                                    out.push_str(&src);
                                    out.push(')');
                                    last_was_newline = false;
                                }
                            }
                        }
                    }
                    _ => {
                        // Unknown tag — just skip the tag itself, text inside will flow through.
                    }
                }
                continue;
            }
        }

        // ----- Entity -----
        if chars[i] == '&' && suppress_depth == 0 {
            if let Some((decoded, end)) = decode_entity(&chars, i) {
                out.push_str(&decoded);
                last_was_newline = false;
                i = end;
                continue;
            }
        }

        // ----- Plain text -----
        if suppress_depth == 0 {
            let ch = chars[i];
            if ch == '\n' || ch == '\r' {
                // Collapse whitespace runs from source.
                if !last_was_newline {
                    out.push(' ');
                }
            } else if ch == '\t' {
                if !last_was_newline {
                    out.push(' ');
                }
            } else {
                out.push(ch);
                last_was_newline = ch == '\n';
            }
        }
        i += 1;
    }

    // Collapse multiple blank lines into at most two newlines.
    collapse_blank_lines(&out)
}

/// Collapse runs of 3+ newlines into exactly 2.
fn collapse_blank_lines(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut newline_count = 0u32;
    for ch in s.chars() {
        if ch == '\n' {
            newline_count += 1;
            if newline_count <= 2 {
                result.push('\n');
            }
        } else {
            newline_count = 0;
            result.push(ch);
        }
    }
    result.trim().to_string()
}

/// Find a substring in a char slice starting at `from`.
fn find_substr(chars: &[char], from: usize, needle: &str) -> Option<usize> {
    let needle_chars: Vec<char> = needle.chars().collect();
    let nlen = needle_chars.len();
    if nlen == 0 || from + nlen > chars.len() {
        return None;
    }
    for start in from..=(chars.len() - nlen) {
        if chars[start..start + nlen] == needle_chars[..] {
            return Some(start);
        }
    }
    None
}

/// Parse a tag at position `i` (where chars[i] == '<').
/// Returns (tag_name, raw_attrs_string, is_closing, is_self_closing, end_position).
fn parse_tag(chars: &[char], i: usize) -> Option<(String, String, bool, bool, usize)> {
    let len = chars.len();
    if i >= len || chars[i] != '<' {
        return None;
    }

    // Find the closing '>'.
    let mut end = i + 1;
    // Track quotes to avoid matching '>' inside attribute values.
    let mut in_quote: Option<char> = None;
    while end < len {
        let c = chars[end];
        match in_quote {
            Some(q) if c == q => in_quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => in_quote = Some(c),
            None if c == '>' => break,
            _ => {}
        }
        end += 1;
    }
    if end >= len {
        return None; // unclosed tag
    }

    // chars[i+1..end] is the tag content.
    let mut j = i + 1;
    let is_closing = j < end && chars[j] == '/';
    if is_closing {
        j += 1;
    }

    // Skip whitespace.
    while j < end && chars[j].is_whitespace() {
        j += 1;
    }

    // Read tag name.
    let name_start = j;
    while j < end && !chars[j].is_whitespace() && chars[j] != '>' && chars[j] != '/' {
        j += 1;
    }
    if j == name_start {
        return None; // no tag name
    }
    let tag_name: String = chars[name_start..j].iter().collect();

    // Rest is attributes.
    let attrs: String = chars[j..end].iter().collect();

    let is_self_closing = end > 0 && chars[end - 1] == '/';

    Some((tag_name, attrs, is_closing, is_self_closing, end + 1))
}

/// Extract an attribute value from a raw attribute string.
fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_lowercase();
    let pattern = format!("{}=", name);
    let pos = lower.find(&pattern)?;
    let after = &attrs[pos + pattern.len()..];
    let after = after.trim_start();

    if let Some(content) = after.strip_prefix('"') {
        let end = content.find('"')?;
        Some(content[..end].to_string())
    } else if let Some(content) = after.strip_prefix('\'') {
        let end = content.find('\'')?;
        Some(content[..end].to_string())
    } else {
        // Unquoted — take until whitespace or end.
        let end = after
            .find(|c: char| c.is_whitespace() || c == '>')
            .unwrap_or(after.len());
        Some(after[..end].to_string())
    }
}

/// Collect text content until a closing tag is found.
/// Returns (collected_text, new_position).
fn collect_until_close(chars: &[char], start: usize, tag: &str) -> (String, usize) {
    let mut text = String::new();
    let mut i = start;
    let len = chars.len();
    let close_pattern: Vec<char> = format!("</{}", tag).chars().collect();

    while i < len {
        // Check for closing tag.
        if chars[i] == '<' {
            let remaining: String = chars[i..].iter().take(close_pattern.len() + 10).collect();
            let remaining_lower = remaining.to_lowercase();
            let close_str: String = close_pattern.iter().collect();
            if remaining_lower.starts_with(&close_str) {
                // Skip past the closing tag.
                if let Some(gt) = chars[i..].iter().position(|&c| c == '>') {
                    return (text, i + gt + 1);
                }
                return (text, len);
            }
            // Skip nested tags (just strip them for link text).
            if let Some(gt) = chars[i..].iter().position(|&c| c == '>') {
                i = i + gt + 1;
                continue;
            }
        }

        if chars[i] == '&' {
            if let Some((decoded, end)) = decode_entity(chars, i) {
                text.push_str(&decoded);
                i = end;
                continue;
            }
        }

        text.push(chars[i]);
        i += 1;
    }
    (text, len)
}

/// Decode an HTML entity starting at position `i` (where chars[i] == '&').
fn decode_entity(chars: &[char], i: usize) -> Option<(String, usize)> {
    let len = chars.len();
    // Find the semicolon within a reasonable range.
    let max_end = (i + 10).min(len);
    let semi_pos = (i + 1..max_end).find(|&j| chars[j] == ';')?;
    let entity: String = chars[i + 1..semi_pos].iter().collect();
    let decoded = match entity.as_str() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "ndash" => "–",
        "mdash" => "—",
        "lsquo" | "rsquo" => "'",
        "ldquo" | "rdquo" => "\"",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        _ if entity.starts_with('#') => {
            let num_str = &entity[1..];
            let code_point = if let Some(hex) = num_str.strip_prefix('x') {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num_str.parse::<u32>().ok()
            };
            if let Some(cp) = code_point {
                if let Some(ch) = char::from_u32(cp) {
                    return Some((ch.to_string(), semi_pos + 1));
                }
            }
            return None;
        }
        _ => return None,
    };
    Some((decoded.to_string(), semi_pos + 1))
}

/// Truncate a string to at most `max_chars` characters, respecting word boundaries.
fn truncate(s: &str, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s.to_string();
    }
    // Find last space before max_chars.
    let truncated = &s[..max_chars];
    if let Some(last_space) = truncated.rfind(' ') {
        if last_space > max_chars / 2 {
            return format!("{}…", &s[..last_space]);
        }
    }
    format!("{}…", truncated)
}

/// Validate that a URL looks reasonable.
fn validate_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("URL is empty".to_string());
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!(
            "URL must start with http:// or https://, got: {}",
            url
        ));
    }
    if url.len() < 10 {
        return Err("URL is too short".to_string());
    }
    Ok(())
}

/// Escape a string for use inside a JSON string value.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                // Other control chars — use unicode escape.
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn run() {
    log(2, "web_fetch skill starting");

    let input = get_input();
    log(2, &format!("Input: {}", input));

    let parsed: FetchInput = match serde_json::from_str(&input) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("Invalid input: {}", e);
            log(4, &msg);
            set_output(&format!("{{\"error\":\"{}\"}}", json_escape(&msg)));
            return;
        }
    };

    if let Err(e) = validate_url(&parsed.url) {
        log(4, &e);
        set_output(&format!("{{\"error\":\"{}\"}}", json_escape(&e)));
        return;
    }

    log(2, &format!("Fetching URL: {}", parsed.url));

    let html = match http_get(&parsed.url) {
        Ok(body) => body,
        Err(e) => {
            let msg = format!("HTTP request failed: {}", e);
            log(4, &msg);
            set_output(&format!("{{\"error\":\"{}\"}}", json_escape(&msg)));
            return;
        }
    };

    if html.is_empty() {
        set_output("{\"error\":\"Empty response body\"}");
        return;
    }

    let mode = ExtractMode::from_str(&parsed.extract_mode);
    let content = html_to_content(&html, mode);

    if content.trim().is_empty() {
        set_output("{\"error\":\"No readable content found\"}");
        return;
    }

    let truncated = truncate(&content, parsed.max_chars);
    let chars = truncated.len();

    let output = format!(
        "{{\"content\":\"{}\",\"url\":\"{}\",\"chars\":{}}}",
        json_escape(&truncated),
        json_escape(&parsed.url),
        chars
    );

    log(2, &format!("Extracted {} chars", chars));
    set_output(&output);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_url_valid() {
        assert!(validate_url("https://example.com").is_ok());
        assert!(validate_url("http://example.com/page").is_ok());
    }

    #[test]
    fn test_validate_url_invalid() {
        assert!(validate_url("").is_err());
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("not-a-url").is_err());
        assert!(validate_url("http://").is_err());
    }

    #[test]
    fn test_strip_script_and_style() {
        let html = "<html><head><style>body{color:red}</style></head><body><script>alert(1)</script>Hello</body></html>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(!result.contains("alert"));
        assert!(!result.contains("color:red"));
        assert!(result.contains("Hello"));
    }

    #[test]
    fn test_strip_nav_footer_header() {
        let html = "<nav>Menu items</nav><main>Content here</main><footer>Copyright</footer>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(!result.contains("Menu items"));
        assert!(!result.contains("Copyright"));
        assert!(result.contains("Content here"));
    }

    #[test]
    fn test_headings_markdown() {
        let html = "<h1>Title</h1><h2>Subtitle</h2><h3>Section</h3>";
        let result = html_to_content(html, ExtractMode::Markdown);
        assert!(result.contains("# Title"));
        assert!(result.contains("## Subtitle"));
        assert!(result.contains("### Section"));
    }

    #[test]
    fn test_headings_text() {
        let html = "<h1>Title</h1><h2>Subtitle</h2>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("Title"));
        assert!(result.contains("Subtitle"));
        assert!(!result.contains("#"));
    }

    #[test]
    fn test_links_markdown() {
        let html = r#"<a href="https://example.com">Click here</a>"#;
        let result = html_to_content(html, ExtractMode::Markdown);
        assert!(result.contains("[Click here](https://example.com)"));
    }

    #[test]
    fn test_links_text() {
        let html = r#"<a href="https://example.com">Click here</a>"#;
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("Click here"));
        assert!(!result.contains("[Click here]"));
    }

    #[test]
    fn test_list_items_markdown() {
        let html = "<ul><li>First</li><li>Second</li><li>Third</li></ul>";
        let result = html_to_content(html, ExtractMode::Markdown);
        assert!(result.contains("- First"));
        assert!(result.contains("- Second"));
        assert!(result.contains("- Third"));
    }

    #[test]
    fn test_bold_italic_markdown() {
        let html =
            "<b>bold</b> and <strong>strong</strong> and <i>italic</i> and <em>emphasis</em>";
        let result = html_to_content(html, ExtractMode::Markdown);
        assert!(result.contains("**bold**"));
        assert!(result.contains("**strong**"));
        assert!(result.contains("*italic*"));
        assert!(result.contains("*emphasis*"));
    }

    #[test]
    fn test_bold_italic_text() {
        let html = "<b>bold</b> and <em>italic</em>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("bold"));
        assert!(result.contains("italic"));
        assert!(!result.contains("**"));
        assert!(!result.contains("*italic*"));
    }

    #[test]
    fn test_paragraphs_create_newlines() {
        let html = "<p>First paragraph.</p><p>Second paragraph.</p>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("First paragraph."));
        assert!(result.contains("Second paragraph."));
        // Should have newline separation.
        assert!(result.contains('\n'));
    }

    #[test]
    fn test_br_tags() {
        let html = "Line one<br>Line two<br/>Line three";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("Line one\nLine two\nLine three"));
    }

    #[test]
    fn test_html_entities() {
        let html = "A &amp; B &lt; C &gt; D &quot;E&quot; &nbsp; F";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("A & B < C > D \"E\""));
        assert!(result.contains("F"));
    }

    #[test]
    fn test_numeric_entities() {
        let html = "&#169; &#x2603;"; // © and ☃
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("©"));
        assert!(result.contains("☃"));
    }

    #[test]
    fn test_truncate_short() {
        let text = "Hello, world!";
        assert_eq!(truncate(text, 100), "Hello, world!");
    }

    #[test]
    fn test_truncate_long() {
        let text = "This is a longer piece of text that needs to be truncated at some point.";
        let result = truncate(text, 30);
        assert!(result.len() <= 35); // allow for ellipsis
        assert!(result.ends_with('…'));
    }

    #[test]
    fn test_extract_mode_from_str() {
        assert_eq!(ExtractMode::from_str("markdown"), ExtractMode::Markdown);
        assert_eq!(ExtractMode::from_str("text"), ExtractMode::Text);
        assert_eq!(ExtractMode::from_str("TEXT"), ExtractMode::Text);
        assert_eq!(ExtractMode::from_str("unknown"), ExtractMode::Markdown);
    }

    #[test]
    fn test_input_deserialization_defaults() {
        let json = r#"{"url": "https://example.com"}"#;
        let input: FetchInput = serde_json::from_str(json).unwrap();
        assert_eq!(input.url, "https://example.com");
        assert_eq!(input.max_chars, 5000);
        assert_eq!(input.extract_mode, "markdown");
    }

    #[test]
    fn test_input_deserialization_custom() {
        let json = r#"{"url": "https://example.com", "max_chars": 1000, "extract_mode": "text"}"#;
        let input: FetchInput = serde_json::from_str(json).unwrap();
        assert_eq!(input.max_chars, 1000);
        assert_eq!(input.extract_mode, "text");
    }

    #[test]
    fn test_nested_suppressed_tags() {
        let html = "<nav><div><a href='#'>Skip</a></div></nav>Main content";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(!result.contains("Skip"));
        assert!(result.contains("Main content"));
    }

    #[test]
    fn test_html_comments_stripped() {
        let html = "Before<!-- this is a comment -->After";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.contains("Before"));
        assert!(result.contains("After"));
        assert!(!result.contains("comment"));
    }

    #[test]
    fn test_json_escape() {
        assert_eq!(json_escape("hello"), "hello");
        assert_eq!(json_escape("line1\nline2"), "line1\\nline2");
        assert_eq!(json_escape(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(json_escape("back\\slash"), "back\\\\slash");
    }

    #[test]
    fn test_collapse_blank_lines() {
        let input = "A\n\n\n\n\nB\n\nC";
        let result = collapse_blank_lines(input);
        assert_eq!(result, "A\n\nB\n\nC");
    }

    #[test]
    fn test_realistic_html() {
        let html = r#"<!DOCTYPE html>
<html>
<head><title>Test Page</title><style>.cls{color:red}</style></head>
<body>
<nav><ul><li>Home</li><li>About</li></ul></nav>
<main>
<h1>Welcome</h1>
<p>This is a <b>test</b> page with <a href="https://example.com">a link</a>.</p>
<h2>Features</h2>
<ul>
<li>Fast</li>
<li>Lightweight</li>
</ul>
</main>
<footer>Copyright 2025</footer>
<script>console.log('hidden');</script>
</body>
</html>"#;
        let result = html_to_content(html, ExtractMode::Markdown);
        assert!(result.contains("# Welcome"));
        assert!(result.contains("## Features"));
        assert!(result.contains("**test**"));
        assert!(result.contains("[a link](https://example.com)"));
        assert!(result.contains("- Fast"));
        assert!(result.contains("- Lightweight"));
        assert!(!result.contains("Home")); // nav stripped
        assert!(!result.contains("Copyright")); // footer stripped
        assert!(!result.contains("console.log")); // script stripped
        assert!(!result.contains("color:red")); // style stripped
    }

    #[test]
    fn test_extract_attr() {
        assert_eq!(
            extract_attr(r#" href="https://example.com" class="link""#, "href"),
            Some("https://example.com".to_string())
        );
        assert_eq!(
            extract_attr(r#" href='https://example.com'"#, "href"),
            Some("https://example.com".to_string())
        );
        assert_eq!(extract_attr(r#" class="link""#, "href"), None);
    }

    #[test]
    fn test_empty_content() {
        let html = "<html><head></head><body><script>var x=1;</script></body></html>";
        let result = html_to_content(html, ExtractMode::Text);
        assert!(result.trim().is_empty());
    }
}
