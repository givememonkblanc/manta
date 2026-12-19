pub(super) fn looks_like_html(s: &str) -> bool {
    let head: String = s.chars().take(512).collect::<String>().to_ascii_lowercase();
    head.contains("<!doctype html") || head.contains("<html") || head.contains("<body")
}

/// Strips HTML comments, `<script>`, `<style>`, `<noscript>`, `<svg>`, and tags,
/// then decodes HTML entities and collapses excessive blank lines.
pub fn html_to_clean_text(html: &str) -> String {
    let mut cleaned = strip_html_comments(html);
    for tag in ["script", "style", "noscript", "svg"] {
        cleaned = strip_tag_blocks(&cleaned, tag);
    }

    let mut out = String::with_capacity(cleaned.len() / 2);
    let mut in_tag = false;
    let mut tag_buf = String::new();

    for ch in cleaned.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let tag = tag_buf
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag.as_str(),
                    "p" | "div"
                        | "br"
                        | "li"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "section"
                        | "article"
                        | "header"
                        | "footer"
                        | "blockquote"
                ) {
                    out.push('\n');
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => out.push(ch),
        }
    }

    let decoded = decode_html_entities(&out);
    let mut lines = Vec::new();
    let mut prev_blank = false;
    for raw_line in decoded.lines() {
        let collapsed: String = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            if !prev_blank && !lines.is_empty() {
                lines.push(String::new());
            }
            prev_blank = true;
        } else {
            lines.push(collapsed);
            prev_blank = false;
        }
    }
    lines.join("\n").trim().to_string()
}

fn strip_tag_blocks(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        let Some(rel_start) = lower[idx..].find(&open_pat) else {
            out.push_str(&input[idx..]);
            break;
        };
        let start = idx + rel_start;
        let after_open = start + open_pat.len();
        // Enforce tag boundary so `<script` does not match `<scripting>`.
        let next_byte = lower.as_bytes().get(after_open).copied();
        if !matches!(next_byte, Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')) {
            out.push_str(&input[idx..after_open]);
            idx = after_open;
            continue;
        }
        out.push_str(&input[idx..start]);
        if let Some(open_gt_rel) = lower[after_open..].find('>') {
            let open_gt = after_open + open_gt_rel;
            if lower[after_open..open_gt].trim_end().ends_with('/') {
                idx = open_gt + 1;
                continue;
            }
            if let Some(rel_end) = lower[open_gt + 1..].find(&close_pat) {
                let after_close = open_gt + 1 + rel_end;
                if let Some(gt) = lower[after_close..].find('>') {
                    idx = after_close + gt + 1;
                    continue;
                }
            }
        }
        break;
    }
    out
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    while idx < input.len() {
        let Some(rel_start) = input[idx..].find("<!--") else {
            out.push_str(&input[idx..]);
            break;
        };
        let start = idx + rel_start;
        out.push_str(&input[idx..start]);
        if let Some(rel_end) = input[start + 4..].find("-->") {
            idx = start + 4 + rel_end + 3;
        } else {
            break;
        }
    }
    out
}

pub(super) fn decode_html_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(semi) = rest.find(';')
            && semi <= 12
        {
            let entity = &rest[1..semi];
            let decoded = match entity {
                "nbsp" => Some(" ".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                "amp" => Some("&".to_string()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(&ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}
