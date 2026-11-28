//! Deterministic prompt prefix ordering for prompt-cache stability.
//!
//! Tools are always sorted alphabetically by name so cache prefixes stay identical across runs.

/// Returns tool names sorted deterministically for stable LLM prompt-cache prefixes.
#[must_use]
pub fn sort_tool_names<T: AsRef<str>>(names: &[T]) -> Vec<String> {
    let mut out: Vec<String> = names.iter().map(|s| s.as_ref().to_owned()).collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_tools_deterministically() {
        assert_eq!(
            sort_tool_names(&["search_kb", "calculator", "web_fetch"]),
            vec!["calculator", "search_kb", "web_fetch"]
        );
    }
}
