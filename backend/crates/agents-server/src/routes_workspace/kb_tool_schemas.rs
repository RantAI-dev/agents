//! OpenAI function-calling schemas for the 5 `rantai-kb` reading tools.

use serde_json::{Value, json};

pub(crate) const KB_TOOL_NAMES: &[&str] = &[
    "kb_search",
    "kb_list_documents",
    "kb_outline",
    "kb_read",
    "kb_query_table",
];

#[must_use]
pub(crate) fn is_kb_tool(name: &str) -> bool {
    KB_TOOL_NAMES.contains(&name)
}

/// OpenAI function-calling schemas for the 5 `rantai-kb` reading tools.
#[must_use]
pub(crate) fn kb_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "kb_search",
                "description": "Hybrid semantic + keyword search across the authorized knowledge bases. Supports versioned/temporal filtering (asOf, includeHistory), per-document caps, pageRange, and section filtering.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "maxChunks": { "type": "integer", "minimum": 1, "maximum": 20 },
                        "maxPerDocument": { "type": "integer", "minimum": 1, "maximum": 10 },
                        "documentIds": { "type": "array", "items": { "type": "string" } },
                        "pageRange": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "integer" },
                                "end": { "type": "integer" }
                            },
                            "required": ["start", "end"]
                        },
                        "section": { "type": "string" },
                        "asOf": { "type": "string", "description": "RFC3339 timestamp for point-in-time document versions" },
                        "includeHistory": { "type": "boolean" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_list_documents",
                "description": "List available documents in the active authorized knowledge bases with their document IDs, titles, versions, and status.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_outline",
                "description": "Inspect the hierarchical outline (sections, chapters/BAB/Bagian/Pasal, pages, figures, and extracted tables) of an authorized document before reading exact ranges.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "documentId": { "type": "string", "description": "Document UUID from kb_search or kb_list_documents" }
                    },
                    "required": ["documentId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_read",
                "description": "Read exact bounded text from an authorized document by section ID, pageStart/pageEnd, chunkStart/chunkEnd, or pagination cursor.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "documentId": { "type": "string" },
                        "section": { "type": "string" },
                        "pageStart": { "type": "integer" },
                        "pageEnd": { "type": "integer" },
                        "chunkStart": { "type": "integer" },
                        "chunkEnd": { "type": "integer" },
                        "cursor": { "type": "string" },
                        "maxChars": { "type": "integer", "minimum": 500, "maximum": 24000 }
                    },
                    "required": ["documentId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_query_table",
                "description": "Run a typed JSON filter/aggregation query against an extracted table (CSV/XLSX/PDF) returned by kb_search or kb_outline. NEVER pass SQL strings! Pass a JSON object matching TableQuery: e.g. {\"select\": [{\"agg\": \"sum\", \"column\": \"revenue_idr\", \"as\": \"total\"}], \"filter\": [{\"column\": \"quarter\", \"op\": \"=\", \"value\": \"Q4\"}], \"group_by\": [], \"order_by\": [], \"include_derived\": false, \"limit\": 25}. Supported agg: sum, avg, min, max, count, count_distinct. Supported filter op: =, !=, >, >=, <, <=, contains, in, between.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "tableId": { "type": "string" },
                        "query": {
                            "type": "object",
                            "description": "Typed TableQuery JSON (NOT SQL)",
                            "properties": {
                                "select": {
                                    "type": "array",
                                    "description": "Items like {\"column\":\"region\"} or {\"agg\":\"sum\",\"column\":\"revenue_idr\",\"as\":\"total\"} or {\"agg\":\"count\"}",
                                    "items": { "type": "object" }
                                },
                                "filter": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "column": { "type": "string" },
                                            "op": { "type": "string" },
                                            "value": {}
                                        }
                                    }
                                },
                                "group_by": { "type": "array", "items": { "type": "string" } },
                                "order_by": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "key": { "type": "string" },
                                            "dir": { "type": "string", "enum": ["asc", "desc"] }
                                        }
                                    }
                                },
                                "include_derived": { "type": "boolean" },
                                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                            }
                        }
                    },
                    "required": ["tableId", "query"]
                }
            }
        }),
    ]
}
