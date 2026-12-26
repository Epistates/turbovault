//! Linear, zero-regex scanner for HTML `<img>` tags.
//!
//! Extracts `src`, `alt`, `title`, `width`, and `height` along with the exact
//! byte range of the `src` value inside the caller's slice so consumers such
//! as `DestinationMap` and the wikilink rewriter can safely update image paths
//! without touching surrounding attributes.

use std::ops::Range;

/// Parsed HTML `<img>` element with source-relative byte ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HtmlImg {
    /// Byte range of the full `<img ...>` tag within the scanned input.
    pub(crate) range: Range<usize>,
    /// Byte range of the `src` attribute's value (excluding surrounding quotes).
    pub(crate) src_range: Range<usize>,
    /// Decoded `src` value.
    pub(crate) src: String,
    /// Decoded `alt` value, empty when omitted.
    pub(crate) alt: String,
    /// Decoded `title` value, when present.
    pub(crate) title: Option<String>,
    /// Positive pixel width, when present.
    pub(crate) width: Option<u32>,
    /// Positive pixel height, when present.
    pub(crate) height: Option<u32>,
}

/// Find every valid `<img ...>` tag with a non-empty `src` attribute in `input`.
pub(crate) fn find_html_imgs(input: &str) -> Vec<HtmlImg> {
    if !input.as_bytes().windows(4).any(|w| {
        w[0] == b'<'
            && w[1].eq_ignore_ascii_case(&b'i')
            && w[2].eq_ignore_ascii_case(&b'm')
            && w[3].eq_ignore_ascii_case(&b'g')
    }) {
        return Vec::new();
    }

    let bytes = input.as_bytes();
    let mut imgs = Vec::new();
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1].eq_ignore_ascii_case(&b'i')
            && bytes[i + 2].eq_ignore_ascii_case(&b'm')
            && bytes[i + 3].eq_ignore_ascii_case(&b'g')
            && matches!(bytes[i + 4], b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'>')
            && let Some(img) = parse_img_tag(input, i)
        {
            i = img.range.end;
            imgs.push(img);
            continue;
        }
        i += 1;
    }
    imgs
}

/// Parse a single `<img ...>` tag starting at byte `start` (`bytes[start] == b'<'`).
pub(crate) fn parse_img_tag(input: &str, start: usize) -> Option<HtmlImg> {
    let bytes = input.as_bytes();
    let mut i = start.checked_add(4)?;
    let mut src: Option<(Range<usize>, String)> = None;
    let mut alt: Option<String> = None;
    let mut title: Option<String> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;

    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let &b = bytes.get(i)?;
        if b == b'>' {
            i += 1;
            break;
        }
        if b == b'/' {
            if bytes.get(i + 1) == Some(&b'>') {
                i += 2;
                break;
            }
            return None;
        }

        // Attribute name
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/' | b'<' | b'"' | b'\'')
        {
            i += 1;
        }
        if i == name_start {
            return None;
        }
        let name = &input[name_start..i];

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            // Boolean attribute (e.g., `ismap`).
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let (val_range, raw_val) = match *bytes.get(i)? {
            quote @ (b'"' | b'\'') => {
                let val_start = i + 1;
                let rel_end = bytes[val_start..].iter().position(|&c| c == quote)?;
                let val_end = val_start + rel_end;
                i = val_end + 1;
                (val_start..val_end, &input[val_start..val_end])
            }
            _ => {
                let val_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'>' | b'"' | b'\'' | b'=' | b'<' | b'`')
                {
                    i += 1;
                }
                if i == val_start {
                    return None;
                }
                // Trailing `/` right before `>` ends the tag, not an unquoted value.
                let val_end = if bytes[i - 1] == b'/' && bytes.get(i) == Some(&b'>') {
                    i -= 1;
                    i
                } else {
                    i
                };
                (val_start..val_end, &input[val_start..val_end])
            }
        };

        if name.eq_ignore_ascii_case("src") {
            let decoded = decode_html_attr(raw_val).trim().to_string();
            if !decoded.is_empty() {
                src = Some((val_range, decoded));
            }
        } else if name.eq_ignore_ascii_case("alt") {
            alt = Some(decode_html_attr(raw_val));
        } else if name.eq_ignore_ascii_case("title") {
            let decoded = decode_html_attr(raw_val);
            if !decoded.is_empty() {
                title = Some(decoded);
            }
        } else if name.eq_ignore_ascii_case("width") {
            width = parse_dim(raw_val);
        } else if name.eq_ignore_ascii_case("height") {
            height = parse_dim(raw_val);
        }
    }

    let (src_range, src) = src?;
    Some(HtmlImg {
        range: start..i,
        src_range,
        src,
        alt: alt.unwrap_or_default(),
        title,
        width,
        height,
    })
}

fn parse_dim(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed)
        .trim();
    digits.parse::<u32>().ok().filter(|&n| n > 0)
}

fn decode_html_attr(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    value
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_self_closing_img_tags() {
        let s =
            r#"<img src="assets/logo.png" alt="Logo" title="Main" width="320" height="120px" />"#;
        let imgs = find_html_imgs(s);
        assert_eq!(imgs.len(), 1);
        let img = &imgs[0];
        assert_eq!(img.src, "assets/logo.png");
        assert_eq!(&s[img.src_range.clone()], "assets/logo.png");
        assert_eq!(img.alt, "Logo");
        assert_eq!(img.title.as_deref(), Some("Main"));
        assert_eq!(img.width, Some(320));
        assert_eq!(img.height, Some(120));
    }

    #[test]
    fn parses_single_quoted_and_unquoted_and_ignores_invalid() {
        let s = r#"<IMG alt='a>b' src='pic%201.png?v=1&amp;x=2'> <img src=bare.svg/> <img alt="no src"> <image src="x">"#;
        let imgs = find_html_imgs(s);
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].alt, "a>b");
        assert_eq!(imgs[0].src, "pic%201.png?v=1&x=2");
        assert_eq!(imgs[1].src, "bare.svg");
    }
}
