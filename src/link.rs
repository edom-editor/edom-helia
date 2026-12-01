//! Links to URLs from `helia-notes-insert` (HEL-0018), besides its links to entries and
//! transclusions. A URL comes from what is typed into the picker or from the clipboard
//! (offered first), or is a bare URL at point or the selection itself, which is turned
//! into a link in place. The link's text is the selection, or is asked for. Each insertion
//! is one transaction. No page is fetched.

use edom_protocol::{BufferId, TxnSource, WireError};

use edom_api::evil::EvilState;
use edom_api::Ed;

/// Whether `text` is a URL to link to: `http://` or `https://` and no blanks.
pub(crate) fn is_url(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && text.len() > "https://".len()
        && !text.chars().any(char::is_whitespace)
}

/// `#link("URL")[text]`, or `#link("URL")` for no text: the URL's quotes and backslashes
/// escaped for the string, the text's `\`, `[` and `]` for the content block.
pub(crate) fn link_markup(url: &str, text: &str) -> String {
    let url = url.replace('\\', "\\\\").replace('"', "\\\"");
    if text.is_empty() {
        format!("#link(\"{url}\")")
    } else {
        format!("#link(\"{url}\")[{}]", escape_text(text))
    }
}

/// `text` for a content block, shown as it is (spec R60): `\`, `[` and `]` escaped, so that
/// the block closes at its last `]` whatever the text ends with.
pub(crate) fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The bare URL at character `pos` of `text`: its character range and the URL. A URL in
/// a string (already a link's target) is not bare. Trailing punctuation is not part of it.
pub(crate) fn url_at(text: &str, pos: usize) -> Option<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let stop = |c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>');
    if pos > chars.len() {
        return None;
    }
    let mut start = pos.min(chars.len());
    while start > 0 && !stop(chars[start - 1]) {
        start -= 1;
    }
    // An opening bracket before it is not part of it (unless it is a link's string).
    while start < pos && matches!(chars[start], '(' | '[') {
        start += 1;
    }
    let mut end = pos;
    while end < chars.len()
        && !(chars[end].is_whitespace() || matches!(chars[end], '"' | '<' | '>'))
    {
        end += 1;
    }
    // Sentence punctuation and a closing bracket the URL does not open stay outside.
    while let Some(&last) = chars[start..end].last() {
        let opened = |open: char| chars[start..end].contains(&open);
        let strip = matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'')
            || (last == ')' && !opened('('))
            || (last == ']' && !opened('['));
        if !strip {
            break;
        }
        end -= 1;
    }
    if start > 0 && chars[start - 1] == '"' {
        return None;
    }
    let url: String = chars[start..end].iter().collect();
    (is_url(&url) && (start..=end).contains(&pos)).then_some((start, end, url))
}

/// Replace characters `start..end` of `buffer` with a link to `url` showing `text`, as
/// one transaction. With no text the link is `#link("URL")[]` and point goes between
/// the brackets, in insert state, for the text to be typed; else point goes after it.
pub(crate) fn helia_replace_with_link(
    ed: &mut Ed,
    buffer: BufferId,
    start: usize,
    end: usize,
    url: &str,
    text: &str,
) -> Result<(), WireError> {
    let empty = text.is_empty();
    let markup = if empty {
        format!("{}[]", link_markup(url, ""))
    } else {
        link_markup(url, text)
    };
    let len = markup.chars().count();
    let at = if empty { start + len - 1 } else { start + len };
    ed.edit(buffer, TxnSource::Native, None, |rec| {
        if end > start {
            rec.delete(start, end)?;
        }
        rec.insert(start, &markup)?;
        rec.set_point(at)
    })?;
    if empty && ed.evil_enabled() {
        ed.evil_set_state_of(buffer, EvilState::Insert);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/helia#R16, packages/helia#R60
    #[test]
    fn urls_and_markup() {
        assert!(is_url("https://example.com/a?b=c"));
        assert!(!is_url("https://"));
        assert!(!is_url("example.com"));
        assert_eq!(
            link_markup("https://a.b/\"q\"\\", "a [b] c"),
            "#link(\"https://a.b/\\\"q\\\"\\\\\")[a \\[b\\] c]"
        );
        assert_eq!(link_markup("https://a.b", ""), "#link(\"https://a.b\")");
    }

    // spec: packages/helia#R60
    #[test]
    fn link_text_ending_in_a_backslash_or_with_brackets_stays_in_its_block() {
        assert_eq!(escape_text(r"C:\"), r"C:\\");
        assert_eq!(
            link_markup("https://a.b", r"dir\"),
            r#"#link("https://a.b")[dir\\]"#
        );
        assert_eq!(escape_text("a [b c"), r"a \[b c");
        assert_eq!(escape_text("x] #y"), r"x\] #y");
    }

    // spec: packages/helia#R16
    #[test]
    fn a_bare_url_at_point() {
        let text = "See https://example.com/x_(y). Or #link(\"https://a.b\")[a].";
        let (s, e, url) = url_at(text, 8).unwrap();
        assert_eq!(url, "https://example.com/x_(y)");
        assert_eq!((s, e), (4, 4 + url.chars().count()));
        // At its first character and just after its last.
        assert!(url_at(text, 4).is_some());
        assert!(url_at(text, e).is_some());
        assert_eq!(url_at(text, 1), None);
        // A link's target is not bare.
        let inside = text.find("a.b").unwrap();
        assert_eq!(url_at(text, inside), None);
        assert_eq!(url_at("(https://a.b/c)", 5).unwrap().2, "https://a.b/c");
    }
}
