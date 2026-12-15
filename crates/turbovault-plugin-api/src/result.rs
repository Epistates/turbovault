//! Building tool results.

use serde::Serialize;
use serde_json::Value;

use crate::CallToolResult;

/// A successful tool result carrying `value` as JSON.
///
/// The model reads the pretty-printed text. A client that validates against
/// the tool's output schema reads `structuredContent`, which MCP allows only
/// for a JSON object, so any other value is sent as text alone.
///
/// # Errors
///
/// If `value` cannot be serialized to JSON.
pub fn json_result<T: Serialize + ?Sized>(value: &T) -> Result<CallToolResult, serde_json::Error> {
    let structured = serde_json::to_value(value)?;
    let mut result = CallToolResult::text(serde_json::to_string_pretty(&structured)?);
    if matches!(structured, Value::Object(_)) {
        result.structured_content = Some(structured);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_object_is_text_and_structured_content() {
        let result = json_result(&json!({"notes": 1})).unwrap();
        assert_eq!(result.text_content().unwrap(), "{\n  \"notes\": 1\n}");
        assert_eq!(result.structured_content, Some(json!({"notes": 1})));
        assert!(!result.is_error);
    }

    #[test]
    fn anything_else_is_text_alone() {
        let result = json_result(&json!([1, 2])).unwrap();
        assert_eq!(result.text_content().unwrap(), "[\n  1,\n  2\n]");
        assert_eq!(result.structured_content, None);
    }
}
