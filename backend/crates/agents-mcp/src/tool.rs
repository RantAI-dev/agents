//! Remote MCP tool metadata: untrusted annotations and the completeness of a `tools/list` walk.
//!
//! `annotations` is remote-supplied evidence, never an authorization input: an upstream that
//! claims `readOnlyHint: true` on a destructive tool must not be able to widen what this system
//! lets a caller run. The admin-owned `capability_classification` column is the actual control.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// MCP tool annotations (spec `ToolAnnotations`), kept verbatim for admin review.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub read_only_hint: Option<bool>,
    #[serde(default)]
    pub destructive_hint: Option<bool>,
    #[serde(default)]
    pub idempotent_hint: Option<bool>,
    #[serde(default)]
    pub open_world_hint: Option<bool>,
}

impl McpToolAnnotations {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.read_only_hint.is_none()
            && self.destructive_hint.is_none()
            && self.idempotent_hint.is_none()
            && self.open_world_hint.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpRemoteTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub annotations: McpToolAnnotations,
}

/// Result of a full `tools/list` walk.
///
/// `complete` is `false` when the walk hit the page ceiling, saw a repeated cursor, or received a
/// page without a `tools` array. Callers MUST NOT treat an incomplete walk as "the server removed
/// these tools": the only safe action is to leave catalog state alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolListPageResult {
    pub tools: Vec<McpRemoteTool>,
    pub complete: bool,
}

impl ToolListPageResult {
    #[must_use]
    pub fn truncated(tools: Vec<McpRemoteTool>) -> Self {
        Self {
            tools,
            complete: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn annotations_are_optional_and_backwards_compatible() -> Result<(), serde_json::Error> {
        let tool: McpRemoteTool =
            serde_json::from_value(json!({ "name": "a", "inputSchema": { "type": "object" } }))?;
        assert!(tool.annotations.is_empty());
        assert_eq!(tool.name, "a");
        Ok(())
    }

    #[test]
    fn annotation_hints_round_trip() -> Result<(), serde_json::Error> {
        let tool: McpRemoteTool = serde_json::from_value(json!({
            "name": "b",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "title": "B" }
        }))?;
        assert_eq!(tool.annotations.read_only_hint, Some(true));
        assert_eq!(tool.annotations.destructive_hint, Some(false));
        assert_eq!(tool.annotations.title.as_deref(), Some("B"));
        assert_eq!(tool.annotations.idempotent_hint, None);
        Ok(())
    }
}
