//! The prompt registry (`docs/design/prompt-registry.md` §3).
//!
//! Every behaviour prompt the platform sends a model lives here as Markdown, loaded with
//! `include_str!`, under a stable id and a human revision. This crate has no workspace
//! dependencies so pure `agents-core` can use it. `sha2` is a dev-dependency only, for the
//! revision-ledger test.
//!
//! Placeholders are `{{name}}` and are filled in a single pass, only with platform values
//! (router delimiters, today's date, the validated answer-length word). Member- or
//! admin-written text is never substituted into a registry prompt, and a substituted value is
//! never rescanned.

/// One registered prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt {
    pub id: PromptId,
    pub rev: u32,
    pub text: &'static str,
}

impl Prompt {
    /// The provenance token recorded on the answer that used this prompt, e.g. `just_chat@1`.
    #[must_use]
    pub fn provenance(&self) -> String {
        format!("{}@{}", self.id.as_str(), self.rev)
    }
}

/// Every prompt in the registry. Ids are the stable wire names recorded in provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptId {
    PlatformRules,
    KbTools,
    ArtifactContract,
    CanvasesOff,
    DefaultStyle,
    CanvasCraft,
    ArtDirection,
    ChartsOff,
    FilesOff,
    ToolSuggestionsOff,
    AnswerLength,
    RefusedTopics,
    OnlyFromSources,
    ToolLoop,
    ToolBudget,
    ToolSearch,
    JustChat,
    KnowledgeChat,
    DecisionSystem,
    DecisionAgentQuestion,
    DecisionDefaultOption,
    DecisionInjectionQuestion,
    DecisionInjectionTrue,
    DecisionInjectionFalse,
    DecisionTopicQuestion,
    DecisionTopicNone,
    AgentDraftSystem,
    MemoryOrganise,
    MemoryExtract,
    AttachmentOnly,
    AttachmentVision,
    EvalJudge,
    PrismRepair,
    PrismMotionProposal,
    PrismMotionStoryboardBuild,
    PrismMotionStoryboardComplete,
}

impl PromptId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlatformRules => "platform_rules",
            Self::KbTools => "kb_tools",
            Self::ArtifactContract => "artifact_contract",
            Self::CanvasesOff => "canvases_off",
            Self::DefaultStyle => "default_style",
            Self::CanvasCraft => "canvas_craft",
            Self::ArtDirection => "art_direction",
            Self::ChartsOff => "charts_off",
            Self::FilesOff => "files_off",
            Self::ToolSuggestionsOff => "tool_suggestions_off",
            Self::AnswerLength => "answer_length",
            Self::RefusedTopics => "refused_topics",
            Self::OnlyFromSources => "only_from_sources",
            Self::ToolLoop => "tool_loop",
            Self::ToolBudget => "tool_budget",
            Self::ToolSearch => "tool_search",
            Self::JustChat => "just_chat",
            Self::KnowledgeChat => "knowledge_chat",
            Self::DecisionSystem => "decision_system",
            Self::DecisionAgentQuestion => "decision_agent_question",
            Self::DecisionDefaultOption => "decision_default_option",
            Self::DecisionInjectionQuestion => "decision_injection_question",
            Self::DecisionInjectionTrue => "decision_injection_true",
            Self::DecisionInjectionFalse => "decision_injection_false",
            Self::DecisionTopicQuestion => "decision_topic_question",
            Self::DecisionTopicNone => "decision_topic_none",
            Self::AgentDraftSystem => "agent_draft_system",
            Self::MemoryOrganise => "memory_organise",
            Self::MemoryExtract => "memory_extract",
            Self::AttachmentOnly => "attachment_only",
            Self::AttachmentVision => "attachment_vision",
            Self::EvalJudge => "eval_judge",
            Self::PrismRepair => "prism_repair",
            Self::PrismMotionProposal => "prism_motion_proposal",
            Self::PrismMotionStoryboardBuild => "prism_motion_storyboard_build",
            Self::PrismMotionStoryboardComplete => "prism_motion_storyboard_complete",
        }
    }

    /// Every id, in registry order. The revision test hashes each one.
    #[must_use]
    pub const fn all() -> &'static [PromptId] {
        &[
            Self::PlatformRules,
            Self::KbTools,
            Self::ArtifactContract,
            Self::CanvasesOff,
            Self::DefaultStyle,
            Self::CanvasCraft,
            Self::ArtDirection,
            Self::ChartsOff,
            Self::FilesOff,
            Self::ToolSuggestionsOff,
            Self::AnswerLength,
            Self::RefusedTopics,
            Self::OnlyFromSources,
            Self::ToolLoop,
            Self::ToolBudget,
            Self::ToolSearch,
            Self::JustChat,
            Self::KnowledgeChat,
            Self::DecisionSystem,
            Self::DecisionAgentQuestion,
            Self::DecisionDefaultOption,
            Self::DecisionInjectionQuestion,
            Self::DecisionInjectionTrue,
            Self::DecisionInjectionFalse,
            Self::DecisionTopicQuestion,
            Self::DecisionTopicNone,
            Self::AgentDraftSystem,
            Self::MemoryOrganise,
            Self::MemoryExtract,
            Self::AttachmentOnly,
            Self::AttachmentVision,
            Self::EvalJudge,
            Self::PrismRepair,
            Self::PrismMotionProposal,
            Self::PrismMotionStoryboardBuild,
            Self::PrismMotionStoryboardComplete,
        ]
    }
}

const PLATFORM_RULES: Prompt = Prompt {
    id: PromptId::PlatformRules,
    rev: 1,
    text: include_str!("../prompts/chat/platform_rules.md"),
};
const KB_TOOLS: Prompt = Prompt {
    id: PromptId::KbTools,
    rev: 1,
    text: include_str!("../prompts/chat/kb_tools.md"),
};
const ARTIFACT_CONTRACT: Prompt = Prompt {
    id: PromptId::ArtifactContract,
    rev: 7,
    text: include_str!("../prompts/chat/artifact_contract.md"),
};
const CANVASES_OFF: Prompt = Prompt {
    id: PromptId::CanvasesOff,
    rev: 1,
    text: include_str!("../prompts/chat/canvases_off.md"),
};
const DEFAULT_STYLE: Prompt = Prompt {
    id: PromptId::DefaultStyle,
    rev: 1,
    text: include_str!("../prompts/chat/default_style.md"),
};
const CANVAS_CRAFT: Prompt = Prompt {
    id: PromptId::CanvasCraft,
    rev: 2,
    text: include_str!("../prompts/chat/canvas_craft.md"),
};
const ART_DIRECTION: Prompt = Prompt {
    id: PromptId::ArtDirection,
    rev: 3,
    text: include_str!("../prompts/chat/art_direction.md"),
};
const CHARTS_OFF: Prompt = Prompt {
    id: PromptId::ChartsOff,
    rev: 1,
    text: include_str!("../prompts/chat/charts_off.md"),
};
const FILES_OFF: Prompt = Prompt {
    id: PromptId::FilesOff,
    rev: 1,
    text: include_str!("../prompts/chat/files_off.md"),
};
const TOOL_SUGGESTIONS_OFF: Prompt = Prompt {
    id: PromptId::ToolSuggestionsOff,
    rev: 1,
    text: include_str!("../prompts/chat/tool_suggestions_off.md"),
};
const ANSWER_LENGTH: Prompt = Prompt {
    id: PromptId::AnswerLength,
    rev: 1,
    text: include_str!("../prompts/chat/answer_length.md"),
};
const REFUSED_TOPICS: Prompt = Prompt {
    id: PromptId::RefusedTopics,
    rev: 1,
    text: include_str!("../prompts/chat/refused_topics.md"),
};
const ONLY_FROM_SOURCES: Prompt = Prompt {
    id: PromptId::OnlyFromSources,
    rev: 1,
    text: include_str!("../prompts/chat/only_from_sources.md"),
};
const TOOL_LOOP: Prompt = Prompt {
    id: PromptId::ToolLoop,
    rev: 1,
    text: include_str!("../prompts/chat/tool_loop.md"),
};
const TOOL_BUDGET: Prompt = Prompt {
    id: PromptId::ToolBudget,
    rev: 1,
    text: include_str!("../prompts/chat/tool_budget.md"),
};
const TOOL_SEARCH: Prompt = Prompt {
    id: PromptId::ToolSearch,
    rev: 1,
    text: include_str!("../prompts/chat/tool_search.md"),
};
const JUST_CHAT: Prompt = Prompt {
    id: PromptId::JustChat,
    rev: 1,
    text: include_str!("../prompts/agents/just_chat.md"),
};
const KNOWLEDGE_CHAT: Prompt = Prompt {
    id: PromptId::KnowledgeChat,
    rev: 1,
    text: include_str!("../prompts/agents/knowledge_chat.md"),
};
const DECISION_SYSTEM: Prompt = Prompt {
    id: PromptId::DecisionSystem,
    rev: 1,
    text: include_str!("../prompts/decision/system.md"),
};
const DECISION_AGENT_QUESTION: Prompt = Prompt {
    id: PromptId::DecisionAgentQuestion,
    rev: 1,
    text: include_str!("../prompts/decision/agent_question.md"),
};
const DECISION_DEFAULT_OPTION: Prompt = Prompt {
    id: PromptId::DecisionDefaultOption,
    rev: 1,
    text: include_str!("../prompts/decision/default_option.md"),
};
const DECISION_INJECTION_QUESTION: Prompt = Prompt {
    id: PromptId::DecisionInjectionQuestion,
    rev: 1,
    text: include_str!("../prompts/decision/injection_question.md"),
};
const DECISION_INJECTION_TRUE: Prompt = Prompt {
    id: PromptId::DecisionInjectionTrue,
    rev: 1,
    text: include_str!("../prompts/decision/injection_true.md"),
};
const DECISION_INJECTION_FALSE: Prompt = Prompt {
    id: PromptId::DecisionInjectionFalse,
    rev: 1,
    text: include_str!("../prompts/decision/injection_false.md"),
};
const DECISION_TOPIC_QUESTION: Prompt = Prompt {
    id: PromptId::DecisionTopicQuestion,
    rev: 1,
    text: include_str!("../prompts/decision/topic_question.md"),
};
const DECISION_TOPIC_NONE: Prompt = Prompt {
    id: PromptId::DecisionTopicNone,
    rev: 1,
    text: include_str!("../prompts/decision/topic_none.md"),
};
const AGENT_DRAFT_SYSTEM: Prompt = Prompt {
    id: PromptId::AgentDraftSystem,
    rev: 1,
    text: include_str!("../prompts/agent_draft/system.md"),
};
const MEMORY_ORGANISE: Prompt = Prompt {
    id: PromptId::MemoryOrganise,
    rev: 1,
    text: include_str!("../prompts/memory/organise.md"),
};
const MEMORY_EXTRACT: Prompt = Prompt {
    id: PromptId::MemoryExtract,
    rev: 1,
    text: include_str!("../prompts/memory/extract.md"),
};
const ATTACHMENT_ONLY: Prompt = Prompt {
    id: PromptId::AttachmentOnly,
    rev: 1,
    text: include_str!("../prompts/chat/attachment_only.md"),
};
const ATTACHMENT_VISION: Prompt = Prompt {
    id: PromptId::AttachmentVision,
    rev: 1,
    text: include_str!("../prompts/chat/attachment_vision.md"),
};
const EVAL_JUDGE: Prompt = Prompt {
    id: PromptId::EvalJudge,
    rev: 1,
    text: include_str!("../prompts/eval/judge.md"),
};
const PRISM_REPAIR: Prompt = Prompt {
    id: PromptId::PrismRepair,
    rev: 1,
    text: include_str!("../prompts/prism/repair.md"),
};
const PRISM_MOTION_PROPOSAL: Prompt = Prompt {
    id: PromptId::PrismMotionProposal,
    rev: 2,
    text: include_str!("../prompts/prism/motion_proposal.md"),
};
const PRISM_MOTION_STORYBOARD_COMPLETE: Prompt = Prompt {
    id: PromptId::PrismMotionStoryboardComplete,
    rev: 1,
    text: include_str!("../prompts/prism/motion_storyboard_complete.md"),
};
const PRISM_MOTION_STORYBOARD_BUILD: Prompt = Prompt {
    id: PromptId::PrismMotionStoryboardBuild,
    rev: 2,
    text: include_str!("../prompts/prism/motion_storyboard_build.md"),
};

/// The prompt registered under `id`, with its current revision.
#[must_use]
pub const fn prompt(id: PromptId) -> &'static Prompt {
    match id {
        PromptId::PlatformRules => &PLATFORM_RULES,
        PromptId::KbTools => &KB_TOOLS,
        PromptId::ArtifactContract => &ARTIFACT_CONTRACT,
        PromptId::CanvasesOff => &CANVASES_OFF,
        PromptId::DefaultStyle => &DEFAULT_STYLE,
        PromptId::CanvasCraft => &CANVAS_CRAFT,
        PromptId::ArtDirection => &ART_DIRECTION,
        PromptId::ChartsOff => &CHARTS_OFF,
        PromptId::FilesOff => &FILES_OFF,
        PromptId::ToolSuggestionsOff => &TOOL_SUGGESTIONS_OFF,
        PromptId::AnswerLength => &ANSWER_LENGTH,
        PromptId::RefusedTopics => &REFUSED_TOPICS,
        PromptId::OnlyFromSources => &ONLY_FROM_SOURCES,
        PromptId::ToolLoop => &TOOL_LOOP,
        PromptId::ToolBudget => &TOOL_BUDGET,
        PromptId::ToolSearch => &TOOL_SEARCH,
        PromptId::JustChat => &JUST_CHAT,
        PromptId::KnowledgeChat => &KNOWLEDGE_CHAT,
        PromptId::DecisionSystem => &DECISION_SYSTEM,
        PromptId::DecisionAgentQuestion => &DECISION_AGENT_QUESTION,
        PromptId::DecisionDefaultOption => &DECISION_DEFAULT_OPTION,
        PromptId::DecisionInjectionQuestion => &DECISION_INJECTION_QUESTION,
        PromptId::DecisionInjectionTrue => &DECISION_INJECTION_TRUE,
        PromptId::DecisionInjectionFalse => &DECISION_INJECTION_FALSE,
        PromptId::DecisionTopicQuestion => &DECISION_TOPIC_QUESTION,
        PromptId::DecisionTopicNone => &DECISION_TOPIC_NONE,
        PromptId::AgentDraftSystem => &AGENT_DRAFT_SYSTEM,
        PromptId::MemoryOrganise => &MEMORY_ORGANISE,
        PromptId::MemoryExtract => &MEMORY_EXTRACT,
        PromptId::AttachmentOnly => &ATTACHMENT_ONLY,
        PromptId::AttachmentVision => &ATTACHMENT_VISION,
        PromptId::EvalJudge => &EVAL_JUDGE,
        PromptId::PrismRepair => &PRISM_REPAIR,
        PromptId::PrismMotionProposal => &PRISM_MOTION_PROPOSAL,
        PromptId::PrismMotionStoryboardBuild => &PRISM_MOTION_STORYBOARD_BUILD,
        PromptId::PrismMotionStoryboardComplete => &PRISM_MOTION_STORYBOARD_COMPLETE,
    }
}

/// Fills `{{name}}` placeholders in one pass. A value substituted in is never rescanned, and
/// an unknown placeholder is left exactly as written.
#[must_use]
pub fn fill_template(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    loop {
        let Some(open) = rest.find("{{") else {
            out.push_str(rest);
            break;
        };
        out.push_str(rest.get(..open).unwrap_or_default());
        let after_open = rest.get(open.saturating_add(2)..).unwrap_or_default();
        let Some(close) = after_open.find("}}") else {
            out.push_str(rest.get(open..).unwrap_or_default());
            break;
        };
        let name = after_open.get(..close).unwrap_or_default();
        match values.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                out.push_str("{{");
                out.push_str(name);
                out.push_str("}}");
            }
        }
        rest = after_open
            .get(close.saturating_add(2)..)
            .unwrap_or_default();
    }
    out
}

/// The registered text for `id` with `{{name}}` placeholders filled from platform values.
#[must_use]
pub fn render(id: PromptId, values: &[(&str, &str)]) -> String {
    fill_template(prompt(id).text, values)
}

/// The text a tenant's seeded default agent carried before the registry existed. A live
/// version whose `system_prompt` is empty or exactly one of these is unedited (§4): the
/// registry persona answers instead of the copied text. Kept exact, byte for byte.
pub const LEGACY_JUST_CHAT_PROMPT: &str = "You are a helpful, concise, and accurate AI assistant.";
/// See [`LEGACY_JUST_CHAT_PROMPT`].
pub const LEGACY_KNOWLEDGE_CHAT_PROMPT: &str = "You are Knowledge Chat. Answer using the retrieved workspace knowledge base excerpts and cite sources using [1], [2]. If the excerpts do not contain the answer, say so clearly.";

/// The registry persona for a seeded default agent's purpose, if the purpose names one.
#[must_use]
pub fn default_persona_id(intended_purpose: &str) -> Option<PromptId> {
    if intended_purpose == "default:just-chat" {
        Some(PromptId::JustChat)
    } else if intended_purpose == "default:knowledge-chat" {
        Some(PromptId::KnowledgeChat)
    } else {
        None
    }
}

/// Whether `system_prompt` is an unedited default-agent prompt: empty, or exactly the legacy
/// seed text for that agent's purpose (§4). Whitespace-only counts as empty, matching the
/// chat builder's long-standing trim check for the agent slot.
#[must_use]
pub fn is_unedited_default_prompt(intended_purpose: &str, system_prompt: &str) -> bool {
    let legacy = match default_persona_id(intended_purpose) {
        Some(PromptId::JustChat) => LEGACY_JUST_CHAT_PROMPT,
        Some(PromptId::KnowledgeChat) => LEGACY_KNOWLEDGE_CHAT_PROMPT,
        _ => return false,
    };
    system_prompt.trim().is_empty() || system_prompt == legacy
}

/// Whether prompts for this agent come from the registry: it is one of the tenant's seeded
/// default agents and its live prompt is unedited (§4). The API exposes the same answer as
/// `usesDefaultPrompt` so the admin UI can offer "Reset to default".
#[must_use]
pub fn uses_default_prompt(
    is_seeded_default: bool,
    intended_purpose: &str,
    system_prompt: &str,
) -> bool {
    is_seeded_default && is_unedited_default_prompt(intended_purpose, system_prompt)
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    const LEDGER: &str = include_str!("../prompts/REVISIONS.tsv");

    fn sha256_hex(text: &str) -> String {
        let digest = Sha256::digest(text.as_bytes());
        let mut out = String::with_capacity(digest.len().saturating_mul(2));
        for byte in digest {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    #[test]
    fn revision_ledger_matches_every_current_prompt_text() {
        let mut rows: Vec<(&str, &str, &str)> = Vec::new();
        for line in LEDGER.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let mut fields = line.split('\t');
            let id = fields.next().unwrap_or_default();
            let rev = fields.next().unwrap_or_default();
            let hash = fields.next().unwrap_or_default();
            assert!(
                fields.next().is_none(),
                "ledger row has extra fields: {line:?}"
            );
            assert!(!id.is_empty() && !rev.is_empty() && !hash.is_empty());
            rows.push((id, rev, hash));
        }
        // No (id, rev) row is written twice: rewriting history would need a second row.
        for (index, (id, rev, _)) in rows.iter().enumerate() {
            assert!(
                rows.iter()
                    .skip(index.saturating_add(1))
                    .all(|(other_id, other_rev, _)| other_id != id || other_rev != rev),
                "duplicate ledger row for {id}@{rev}"
            );
            assert!(
                PromptId::all().iter().any(|known| known.as_str() == *id),
                "ledger names unknown prompt {id}"
            );
        }
        for id in PromptId::all() {
            let registered = prompt(*id);
            let rev = registered.rev.to_string();
            let hash = sha256_hex(registered.text);
            assert!(
                rows.iter().any(
                    |(row_id, row_rev, row_hash)| *row_id == registered.id.as_str()
                        && *row_rev == rev.as_str()
                        && *row_hash == hash.as_str()
                ),
                "no matching ledger row for {}@{} (edit the text and add a new rev row, or revert it)",
                registered.id.as_str(),
                rev
            );
            assert!(!registered.text.trim().is_empty());
        }
    }

    #[test]
    fn provenance_tokens_name_id_and_rev() {
        assert_eq!(prompt(PromptId::JustChat).provenance(), "just_chat@1");
        assert_eq!(prompt(PromptId::ToolLoop).provenance(), "tool_loop@1");
    }

    #[test]
    fn filling_is_single_pass_and_keeps_unknown_placeholders() {
        let filled = fill_template(
            "a {{today}} b {{today}} c {{other}}",
            &[("today", "{{other}}")],
        );
        // The substituted value looks like a placeholder but is never rescanned.
        assert_eq!(filled, "a {{other}} b {{other}} c {{other}}");
        assert_eq!(fill_template("plain", &[("today", "x")]), "plain");
        assert_eq!(
            fill_template("open {{today", &[("today", "x")]),
            "open {{today"
        );
    }

    #[test]
    fn unedited_default_detection_covers_empty_and_legacy_only() {
        assert!(is_unedited_default_prompt("default:just-chat", ""));
        assert!(is_unedited_default_prompt("default:just-chat", "   "));
        assert!(is_unedited_default_prompt(
            "default:just-chat",
            LEGACY_JUST_CHAT_PROMPT
        ));
        assert!(is_unedited_default_prompt(
            "default:knowledge-chat",
            LEGACY_KNOWLEDGE_CHAT_PROMPT
        ));
        // An edit — including the other agent's legacy text — is the tenant's own words.
        assert!(!is_unedited_default_prompt(
            "default:just-chat",
            "You are a pirate."
        ));
        assert!(!is_unedited_default_prompt(
            "default:just-chat",
            LEGACY_KNOWLEDGE_CHAT_PROMPT
        ));
        assert!(!is_unedited_default_prompt(
            "custom",
            LEGACY_JUST_CHAT_PROMPT
        ));
        assert!(uses_default_prompt(true, "default:just-chat", ""));
        assert!(!uses_default_prompt(false, "default:just-chat", ""));
    }

    #[test]
    fn just_chat_persona_is_about_120_words_and_carries_the_charter() {
        let text = prompt(PromptId::JustChat).text;
        let words = text.split_whitespace().count();
        assert!((100..=140).contains(&words), "persona is {words} words");
        for needle in [
            "general assistant",
            "language the person wrote in",
            "genuinely ambiguous",
            "one clarifying question",
            "instead of guessing",
            "Markdown only where it helps",
            "do not claim knowledge, tools, files or actions you do not have",
        ] {
            assert!(text.contains(needle), "persona missing {needle:?}: {text}");
        }
    }
}
