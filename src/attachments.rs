//! Chamber-local attachment paths and inline Markdown link destinations.

use std::path::{Path, PathBuf};

pub const ATTACHMENTS_SUBDIR: &str = "messages/attachments";

/// One inline markdown link destination located in a message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownLink {
    /// Byte range of the destination alone — exactly the text to splice when
    /// rewriting, leaving link text and any title untouched.
    pub span: std::ops::Range<usize>,
    /// Byte offset of the `!` that makes this CommonMark image syntax, if
    /// present.
    pub bang_at: Option<usize>,
}

/// Byte offset of the `[` matching the `]` at `close`, scanning backwards and
/// tracking bracket depth. `None` if the brackets are unbalanced.
fn matching_open_bracket(body: &str, close: usize) -> Option<usize> {
    let mut depth = 1u32;
    for (i, c) in body[..close].char_indices().rev() {
        match c {
            ']' => depth += 1,
            '[' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Locate inline markdown link destinations (`[text](dest)` and
/// `![text](dest)`), in order. Handles balanced parentheses inside the
/// destination and an optional CommonMark title (`[a](/url "title")`), both of
/// which stay outside the returned span.
pub fn markdown_links(body: &str) -> Vec<MarkdownLink> {
    let mut links = Vec::new();
    let mut pos = 0;
    while let Some(open) = body[pos..].find("](") {
        let bracket_close = pos + open;
        let content_start = bracket_close + 2;
        let Some(open_bracket) = matching_open_bracket(body, bracket_close) else {
            pos = content_start;
            continue;
        };
        // Find the matching close paren, allowing balanced pairs inside the
        // destination (CommonMark permits them unescaped).
        let mut depth = 1u32;
        let mut content_end = None;
        for (i, c) in body[content_start..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        content_end = Some(content_start + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(content_end) = content_end else {
            break;
        };
        pos = content_end + 1;

        // The destination is the first whitespace-delimited token; anything
        // after it (a quoted title) stays outside the rewrite span.
        let content = &body[content_start..content_end];
        let dest_start = content_start + (content.len() - content.trim_start().len());
        let dest = &body[dest_start..content_end];
        let dest_end = dest_start + dest.find(char::is_whitespace).unwrap_or(dest.len());

        // Image syntax is `![alt](dest)`: find the `[` that *matches* this
        // link's `]` so an outer link does not inherit an inner image's marker.
        let bang_at = body[..open_bracket]
            .ends_with('!')
            .then(|| open_bracket - 1);

        links.push(MarkdownLink {
            span: dest_start..dest_end,
            bang_at,
        });
    }
    links
}

/// Resolve a relative link to a regular file inside the chamber. Resolve
/// symlinks before checking containment and exclude private `.cryo/` paths
/// and `cryo.toml`, which can hold credentials.
pub fn resolve_local_attachment(dir: &Path, target: &str) -> Option<PathBuf> {
    if target.is_empty()
        || target.contains("://")
        || target.starts_with('/')
        || target.starts_with('#')
        || target.starts_with("mailto:")
    {
        return None;
    }
    let candidate = dir.join(target);
    if !candidate.is_file() {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    let resolved = candidate.canonicalize().ok()?;
    if !resolved.starts_with(&root) {
        return None;
    }
    if resolved.file_name().is_some_and(|name| name == "cryo.toml") {
        return None;
    }
    if resolved
        .strip_prefix(&root)
        .ok()?
        .components()
        .any(|c| c.as_os_str() == ".cryo")
    {
        return None;
    }
    Some(resolved)
}

#[cfg(test)]
#[path = "unit_tests/attachments.rs"]
mod tests;
