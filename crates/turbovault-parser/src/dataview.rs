//! Conservative interpretation of Dataview-style field literals.
use crate::InlineField;
use chrono::{DateTime, FixedOffset, NaiveDate};

/// A literal field value. Expressions are never evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    /// Null literal.
    Null,
    /// Boolean literal.
    Boolean(bool),
    /// JSON number, including exact signed and unsigned integers.
    Number(serde_json::Number),
    /// Calendar date in YYYY-MM-DD form.
    Date(NaiveDate),
    /// Timestamp with explicit offset.
    Timestamp(DateTime<FixedOffset>),
    /// A wiki destination with optional display name.
    Link {
        /// Target, including any fragment.
        target: String,
        /// Optional alias.
        alias: Option<String>,
    },
    /// Comma-separated values, optionally enclosed in brackets.
    List(Vec<Self>),
    /// Plain or quoted text, including unsupported expressions.
    Text(String),
}

impl InlineField {
    /// Interpret a literal without changing the original field or source span.
    pub fn typed_value(&self) -> FieldValue {
        parse(self.value.trim(), 0, false).unwrap_or_else(|| FieldValue::Text(self.value.clone()))
    }
}

fn parse(raw: &str, depth: usize, list: bool) -> Option<FieldValue> {
    use FieldValue::*;
    if depth > 16 {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut nesting = 0usize;
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, c) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            _ if quoted => {}
            '[' => nesting += 1,
            ']' => nesting = nesting.checked_sub(1)?,
            ',' if nesting == 0 => {
                let item = raw[start..i].trim();
                if item.is_empty() {
                    return None;
                }
                parts.push(parse(item, depth + 1, false)?);
                start = i + 1;
            }
            _ => {}
        }
    }
    if quoted || nesting != 0 || escaped {
        return None;
    }
    if start > 0 {
        let item = raw[start..].trim();
        if item.is_empty() {
            return None;
        }
        parts.push(parse(item, depth + 1, false)?);
        return Some(List(parts));
    }
    if list {
        return Some(List(vec![parse(raw, depth + 1, false)?]));
    }
    if let Some(inner) = raw.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
        && !inner.contains(['[', ']'])
    {
        let (target, alias) = inner
            .split_once('|')
            .map_or((inner, None), |(t, a)| (t, Some(a.trim().to_owned())));
        return (!target.trim().is_empty()).then(|| Link {
            target: target.trim().into(),
            alias,
        });
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.trim().is_empty() {
            return Some(List(Vec::new()));
        }
        return parse(inner.trim(), depth + 1, true);
    }
    Some(match raw {
        "true" => Boolean(true),
        "false" => Boolean(false),
        "null" => Null,
        _ if raw.starts_with('"') => Text(serde_json::from_str(raw).ok()?),
        _ => {
            if raw.len() == 10
                && raw.as_bytes()[4] == b'-'
                && raw.as_bytes()[7] == b'-'
                && let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            {
                Date(d)
            } else if let Ok(t) = DateTime::parse_from_rfc3339(raw) {
                Timestamp(t)
            } else if let Ok(number) = raw.parse::<serde_json::Number>() {
                Number(number)
            } else {
                Text(raw.into())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::FieldValue::{self, *};
    use crate::InlineField;

    fn typed(value: &str) -> FieldValue {
        InlineField {
            name: "field".into(),
            value: value.into(),
            range: 0..0,
            hidden_key: false,
        }
        .typed_value()
    }

    fn text(value: &str) -> FieldValue {
        Text(value.into())
    }

    #[test]
    fn scalars_are_typed() {
        assert_eq!(typed(" true "), Boolean(true));
        assert_eq!(typed("null"), Null);
        assert_eq!(typed("-12"), Number((-12).into()));
        assert_eq!(
            typed("2.5"),
            Number(serde_json::Number::from_f64(2.5).unwrap())
        );
        assert_eq!(
            typed("2026-12-14"),
            Date(chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap())
        );
        assert!(matches!(typed("2026-12-14T09:30:00+01:00"), Timestamp(_)));
        assert_eq!(typed(r#""a, \"b\"""#), text(r#"a, "b""#));
    }

    #[test]
    fn links_and_lists_keep_their_structure() {
        assert_eq!(
            typed("[[Project#Plan| The plan ]]"),
            Link {
                target: "Project#Plan".into(),
                alias: Some("The plan".into()),
            }
        );
        assert_eq!(
            typed("[[A]], [b, 2]"),
            List(vec![
                Link {
                    target: "A".into(),
                    alias: None
                },
                List(vec![text("b"), Number(2.into())]),
            ])
        );
        assert_eq!(typed("[]"), List(Vec::new()));
        assert_eq!(typed("[one]"), List(vec![text("one")]));
    }

    #[test]
    fn anything_unclear_stays_the_text_it_was() {
        for raw in [
            "a,,b",
            "[unclosed",
            "closed]",
            "\"open",
            "[[]]",
            "2026-13-01",
            "+1",
            "1e400",
            "this.file.name + 1",
        ] {
            assert_eq!(typed(raw), text(raw), "{raw}");
        }
        let nested = format!("{}x{}", "[".repeat(40), "]".repeat(40));
        assert_eq!(typed(&nested), text(&nested));
    }
}
