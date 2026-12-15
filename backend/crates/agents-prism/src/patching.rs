//! Targeted `data-rid` patching and the parent↔iframe comment-bridge handshake.
//!
//! The bridge nonce is checked with a fixed-size SHA-256 digest comparison so
//! the comparison time does not depend on the length of the attacker's nonce.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use utoipa::ToSchema;

use crate::PrismError;

/// One structured edit produced by a *Send to agent* comment annotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RidPatchOp {
    pub rid: String,
    pub replace_inner_html: String,
}

/// Policy for patch content. Comment-sourced content must never inject scripts
/// unless a trusted caller explicitly opts in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PatchOptions {
    pub allow_script: bool,
}

/// Payload posted from the sandboxed content origin over a `MessageChannel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentBridgeHandshake {
    pub nonce: String,
    pub user_gesture_confirmed: bool,
}

/// Verifies the handshake before a comment annotation may be sent to an agent.
///
/// The parent is still responsible for checking `event.source === iframe.contentWindow`;
/// that browser-side fact cannot be established from the posted payload.
pub fn verify_bridge_message(
    expected_nonce: &str,
    msg: &CommentBridgeHandshake,
) -> Result<(), PrismError> {
    if expected_nonce.is_empty() || msg.nonce.is_empty() {
        return Err(PrismError::EmptyNonce);
    }

    let expected = Sha256::digest(expected_nonce.as_bytes());
    let provided = Sha256::digest(msg.nonce.as_bytes());
    if !bool::from(expected.as_slice().ct_eq(provided.as_slice())) {
        return Err(PrismError::NonceMismatch);
    }
    if !msg.user_gesture_confirmed {
        return Err(PrismError::UserGestureRequired);
    }
    Ok(())
}

/// Applies structured patches to the element carrying each exact `data-rid`.
///
/// Script-bearing replacement content is rejected by default.
pub fn apply_data_rid_patches(html: &str, ops: &[RidPatchOp]) -> Result<String, PrismError> {
    apply_data_rid_patches_with_options(html, ops, &PatchOptions::default())
}

/// Applies structured patches under an explicit content policy.
pub fn apply_data_rid_patches_with_options(
    html: &str,
    ops: &[RidPatchOp],
    options: &PatchOptions,
) -> Result<String, PrismError> {
    if ops.is_empty() {
        return Ok(html.to_owned());
    }

    let mut replacements: HashMap<&str, &str> = HashMap::new();
    for op in ops {
        if !options.allow_script && contains_script_tag(&op.replace_inner_html) {
            return Err(PrismError::ScriptInPatchContent);
        }
        if replacements
            .insert(op.rid.as_str(), op.replace_inner_html.as_str())
            .is_some()
        {
            return Err(PrismError::DuplicateRid(op.rid.clone()));
        }
    }

    let targets = find_rid_ranges(html, &replacements)?;
    let mut output = html.to_owned();
    // Descending offsets keep earlier byte ranges valid after each replacement.
    for (rid, start, end) in targets.into_iter().rev() {
        let replacement = replacements.get(rid.as_str()).copied().unwrap_or("");
        let mut next = String::with_capacity(output.len().saturating_add(replacement.len()));
        next.push_str(output.get(..start).unwrap_or(""));
        next.push_str(replacement);
        next.push_str(output.get(end..).unwrap_or(""));
        output = next;
    }
    Ok(output)
}

#[derive(Debug)]
struct OpenElement {
    tag: String,
    rid: Option<String>,
    inner_start: usize,
}

/// Locates the inner-content range of each requested `data-rid` element.
fn find_rid_ranges(
    html: &str,
    wanted: &HashMap<&str, &str>,
) -> Result<Vec<(String, usize, usize)>, PrismError> {
    let len = html.len();
    let mut position = 0usize;
    let mut stack: Vec<OpenElement> = Vec::new();
    let mut found: Vec<(String, usize, usize)> = Vec::new();

    while position < len {
        if html.as_bytes().get(position).copied() != Some(b'<') {
            position += 1;
            continue;
        }

        if starts_with_at(html, position, "<!--") {
            let comment_end = html
                .get(position + 4..)
                .and_then(|rest| rest.find("-->"))
                .map(|relative| position + 4 + relative + 3)
                .unwrap_or(len);
            position = comment_end;
            continue;
        }
        if starts_with_at(html, position, "<!") {
            let declaration_end = html
                .get(position + 2..)
                .and_then(|rest| rest.find('>'))
                .map(|relative| position + 2 + relative + 1)
                .unwrap_or(len);
            position = declaration_end;
            continue;
        }

        let closing = starts_with_at(html, position, "</");
        let name_start = position + if closing { 2 } else { 1 };
        let name_end = html
            .get(name_start..)
            .and_then(|rest| {
                rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == ':'))
            })
            .map(|relative| name_start + relative)
            .unwrap_or(len);
        let name = html.get(name_start..name_end).unwrap_or("");
        if name.is_empty() {
            position += 1;
            continue;
        }

        let Some(tag_end) = find_tag_end(html, name_end) else {
            position += 1;
            continue;
        };
        let tag = name.to_ascii_lowercase();

        if closing {
            if let Some(open_index) = stack.iter().rposition(|element| element.tag == tag) {
                let open = stack.remove(open_index);
                if let Some(rid) = open.rid
                    && wanted.contains_key(rid.as_str())
                {
                    found.push((rid, open.inner_start, position));
                }
            }
            position = tag_end + 1;
            continue;
        }

        let attributes = html.get(name_end..tag_end).unwrap_or("");
        let self_closing = attributes.trim_end().ends_with('/');
        if is_void_element(&tag) || self_closing {
            position = tag_end + 1;
            continue;
        }

        if is_raw_text_element(&tag) {
            // Raw-text and escapable raw-text elements can hold markup-like text; skip them so a
            // string inside one cannot fake an element boundary.
            let close_token = format!("</{tag}");
            let resume = html
                .get(tag_end + 1..)
                .and_then(|rest| find_raw_text_close(rest, &close_token))
                .map(|relative| tag_end + 1 + relative)
                .unwrap_or(len);
            position = resume;
            continue;
        }

        stack.push(OpenElement {
            tag,
            rid: parse_data_rid(attributes),
            inner_start: tag_end + 1,
        });
        position = tag_end + 1;
    }

    for rid in wanted.keys() {
        let count = found
            .iter()
            .filter(|(candidate, _, _)| candidate == rid)
            .count();
        if count == 0 {
            return Err(PrismError::RidNotFound((*rid).to_owned()));
        }
        if count > 1 {
            return Err(PrismError::DuplicateRid((*rid).to_owned()));
        }
    }

    found.retain(|(rid, _, _)| wanted.contains_key(rid.as_str()));
    found.sort_by_key(|(_, start, _)| *start);
    // A parent and its child (or any two ranges that share bytes) cannot both be replaced:
    // applying the inner edit would move the outer range's end. Reject before anything changes.
    for pair in found.windows(2) {
        let (Some((first_rid, _first_start, first_end)), Some((second_rid, second_start, _))) =
            (pair.first(), pair.get(1))
        else {
            continue;
        };
        if *second_start < *first_end {
            return Err(PrismError::OverlappingRids(
                first_rid.clone(),
                second_rid.clone(),
            ));
        }
    }
    Ok(found)
}

/// Elements whose content is text, not markup (HTML raw-text and escapable raw-text elements).
/// `plaintext` never closes, so scanning resumes at the end of the input.
fn is_raw_text_element(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "textarea"
            | "title"
            | "xmp"
            | "noscript"
            | "iframe"
            | "noembed"
            | "noframes"
            | "plaintext"
    )
}

fn starts_with_at(value: &str, offset: usize, prefix: &str) -> bool {
    value
        .get(offset..)
        .is_some_and(|rest| rest.starts_with(prefix))
}

/// Byte offset of the closing `>` of a tag, ignoring quotes inside attributes.
fn find_tag_end(html: &str, from: usize) -> Option<usize> {
    let mut position = from;
    let mut quote: Option<u8> = None;
    while let Some(byte) = html.as_bytes().get(position).copied() {
        match quote {
            Some(active) if byte == active => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(position),
            None => {}
        }
        position += 1;
    }
    None
}

fn parse_data_rid(attributes: &str) -> Option<String> {
    let bytes = attributes.as_bytes();
    let mut position = 0usize;
    while position < bytes.len() {
        while bytes
            .get(position)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'/')
        {
            position += 1;
        }
        if position >= bytes.len() {
            break;
        }

        let name_start = position;
        while bytes.get(position).is_some_and(|byte| {
            !byte.is_ascii_whitespace() && *byte != b'=' && *byte != b'>' && *byte != b'/'
        }) {
            position += 1;
        }
        let name = attributes.get(name_start..position).unwrap_or("");

        while bytes
            .get(position)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            position += 1;
        }
        let mut value = None;
        if bytes.get(position).copied() == Some(b'=') {
            position += 1;
            while bytes
                .get(position)
                .is_some_and(|byte| byte.is_ascii_whitespace())
            {
                position += 1;
            }
            match bytes.get(position).copied() {
                Some(quote @ (b'"' | b'\'')) => {
                    position += 1;
                    let value_start = position;
                    while bytes.get(position).is_some_and(|byte| *byte != quote) {
                        position += 1;
                    }
                    value = attributes.get(value_start..position).map(str::to_owned);
                    if bytes.get(position).copied() == Some(quote) {
                        position += 1;
                    }
                }
                Some(_) => {
                    let value_start = position;
                    while bytes
                        .get(position)
                        .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
                    {
                        position += 1;
                    }
                    value = attributes.get(value_start..position).map(str::to_owned);
                }
                None => {}
            }
        }
        if name.eq_ignore_ascii_case("data-rid") {
            return value;
        }
    }
    None
}

fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Finds a raw-text end tag only where its name actually ends, so `</scriptx` is not `</script`.
fn find_raw_text_close(haystack: &str, close_token: &str) -> Option<usize> {
    let mut from = 0usize;
    while let Some(rel) = find_ascii_ci(haystack.get(from..).unwrap_or(""), close_token) {
        let start = from.saturating_add(rel);
        let after = haystack
            .as_bytes()
            .get(start.saturating_add(close_token.len()))
            .copied();
        if after.is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/')) {
            return Some(start);
        }
        from = start.saturating_add(1);
    }
    None
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let expected = needle.as_bytes();
    if expected.is_empty() {
        return Some(0);
    }
    let mut position = 0usize;
    while position.saturating_add(expected.len()) <= haystack.len() {
        let matched = expected.iter().enumerate().all(|(offset, wanted)| {
            haystack
                .as_bytes()
                .get(position + offset)
                .is_some_and(|actual| actual.eq_ignore_ascii_case(wanted))
        });
        if matched {
            return Some(position);
        }
        position += 1;
    }
    None
}

/// Detects `<script` openings with arbitrary case and internal whitespace.
fn contains_script_tag(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut position = 0usize;
    while position < bytes.len() {
        if bytes.get(position).copied() != Some(b'<') {
            position += 1;
            continue;
        }
        let mut name_start = position + 1;
        while bytes
            .get(name_start)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            name_start += 1;
        }
        let tail = value.get(name_start..).unwrap_or("");
        if let Some(word) = tail.get(..6)
            && word.eq_ignore_ascii_case("script")
            && tail
                .as_bytes()
                .get(6)
                .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || b"-_".contains(byte)))
        {
            return true;
        }
        position += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(rid: &str, content: &str) -> RidPatchOp {
        RidPatchOp {
            rid: rid.to_owned(),
            replace_inner_html: content.to_owned(),
        }
    }

    // The workspace denies panic!/unwrap!, so tests assert the precondition and
    // use a let-else to obtain the value on the impossible failure path.
    fn patched_ok(result: Result<String, PrismError>) -> Option<String> {
        assert!(result.is_ok(), "patch should succeed: {result:?}");
        result.ok()
    }

    #[test]
    fn patches_only_the_element_carrying_the_rid() {
        let html = "<main><h1 data-rid=\"title\">old title</h1><p>untouched</p></main>";
        let result = apply_data_rid_patches(html, &[op("title", "<em>new title</em>")]);
        let Some(patched) = patched_ok(result) else {
            return;
        };
        assert_eq!(
            patched,
            "<main><h1 data-rid=\"title\"><em>new title</em></h1><p>untouched</p></main>"
        );
        assert!(patched.contains("<p>untouched</p>"));
    }

    #[test]
    fn nested_same_tag_elements_do_not_confuse_the_end_tag() {
        let html = "<section data-rid=\"outer\"><section>keep me</section>replace me</section>";
        let result = apply_data_rid_patches(html, &[op("outer", "<b>done</b>")]);
        let Some(patched) = patched_ok(result) else {
            return;
        };
        assert_eq!(patched, "<section data-rid=\"outer\"><b>done</b></section>");
    }

    #[test]
    fn multiple_rids_are_patched_in_one_pass_right_to_left() {
        let html = "<div data-rid=\"first\">one</div><span data-rid=\"second\">two</span>";
        let result = apply_data_rid_patches(html, &[op("first", "1"), op("second", "2")]);
        let Some(patched) = patched_ok(result) else {
            return;
        };
        assert_eq!(
            patched,
            "<div data-rid=\"first\">1</div><span data-rid=\"second\">2</span>"
        );
    }

    #[test]
    fn attributes_with_single_quotes_and_extra_attributes_are_found() {
        let html = "<div class='card' data-rid='card' id='x'>old</div>";
        let result = apply_data_rid_patches(html, &[op("card", "new")]);
        let Some(patched) = patched_ok(result) else {
            return;
        };
        assert_eq!(
            patched,
            "<div class='card' data-rid='card' id='x'>new</div>"
        );
    }

    #[test]
    fn missing_rid_is_reported() {
        let html = "<div data-rid=\"known\">old</div>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("missing", "new")]),
            Err(PrismError::RidNotFound("missing".to_owned()))
        );
    }

    #[test]
    fn duplicate_rid_is_reported() {
        let html = "<p data-rid=\"dup\">a</p><p data-rid=\"dup\">b</p>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("dup", "new")]),
            Err(PrismError::DuplicateRid("dup".to_owned()))
        );
    }

    #[test]
    fn a_comment_placeholder_is_not_an_element_target() {
        let html = "<!-- data-rid=\"ghost\" -->";
        assert_eq!(
            apply_data_rid_patches(html, &[op("ghost", "new")]),
            Err(PrismError::RidNotFound("ghost".to_owned()))
        );
    }

    #[test]
    fn script_tags_in_comment_patch_content_require_explicit_permission() {
        let html = "<div data-rid=\"body\">old</div>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("body", "<ScRiPt>alert(1)</ScRiPt>")]),
            Err(PrismError::ScriptInPatchContent)
        );
        assert_eq!(
            apply_data_rid_patches(html, &[op("body", "< script >alert(1)</ script >")]),
            Err(PrismError::ScriptInPatchContent)
        );

        let allowed = apply_data_rid_patches_with_options(
            html,
            &[op("body", "<script>alert(1)</script>")],
            &PatchOptions { allow_script: true },
        );
        let Some(patched) = patched_ok(allowed) else {
            return;
        };
        assert_eq!(
            patched,
            "<div data-rid=\"body\"><script>alert(1)</script></div>"
        );
    }

    #[test]
    fn a_closing_name_prefix_without_a_boundary_does_not_end_a_raw_text_element() {
        let html = "<div data-rid=\"body\"><script>const decoy = \"</scriptx><span data-rid='ghost'>fake</span>\";</script><p data-rid=\"real\">old</p></div>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("ghost", "new")]),
            Err(PrismError::RidNotFound("ghost".to_owned())),
            "</scriptx is not the script end tag"
        );
        // Control: the real script end tag still ends the raw-text element and later elements patch.
        let Some(patched) = patched_ok(apply_data_rid_patches(html, &[op("real", "new")])) else {
            return;
        };
        assert_eq!(
            patched,
            "<div data-rid=\"body\"><script>const decoy = \"</scriptx><span data-rid='ghost'>fake</span>\";</script><p data-rid=\"real\">new</p></div>"
        );
    }

    #[test]
    fn script_text_is_not_scanned_as_markup() {
        let html = "<div data-rid=\"body\"><script>\"<p data-rid='fake'>\"</script>old</div>";
        let result = apply_data_rid_patches(html, &[op("body", "new")]);
        let Some(patched) = patched_ok(result) else {
            return;
        };
        assert_eq!(patched, "<div data-rid=\"body\">new</div>");
    }

    #[test]
    fn overlapping_parent_and_child_patches_are_rejected_naming_both() {
        let html = "<div data-rid=\"o\"><b data-rid=\"i\">X</b></div><p>Keep</p>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("o", "New"), op("i", "Longer")]),
            Err(PrismError::OverlappingRids("o".to_owned(), "i".to_owned()))
        );
        // Reversed op order names the same pair in document order.
        assert_eq!(
            apply_data_rid_patches(html, &[op("i", "Longer"), op("o", "New")]),
            Err(PrismError::OverlappingRids("o".to_owned(), "i".to_owned()))
        );
    }

    #[test]
    fn adjacent_and_separate_patches_are_accepted() {
        let adjacent = "<div data-rid=\"a\">x</div><div data-rid=\"b\">y</div>";
        let Some(patched) = patched_ok(apply_data_rid_patches(
            adjacent,
            &[op("a", "1"), op("b", "2")],
        )) else {
            return;
        };
        assert_eq!(
            patched,
            "<div data-rid=\"a\">1</div><div data-rid=\"b\">2</div>"
        );

        let separate = "<p data-rid=\"a\">🙂é</p>keep<p data-rid=\"b\">中文</p>";
        let Some(patched) = patched_ok(apply_data_rid_patches(
            separate,
            &[op("a", "🙂🙂"), op("b", "字")],
        )) else {
            return;
        };
        assert_eq!(
            patched,
            "<p data-rid=\"a\">🙂🙂</p>keep<p data-rid=\"b\">字</p>"
        );
    }

    #[test]
    fn overlapping_multibyte_patches_are_rejected() {
        let html = "<div data-rid=\"o\">🙂<b data-rid=\"i\">中文é</b></div>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("o", "x"), op("i", "y")]),
            Err(PrismError::OverlappingRids("o".to_owned(), "i".to_owned()))
        );
        // The inner patch alone is valid input and is accepted.
        let Some(patched) = patched_ok(apply_data_rid_patches(html, &[op("i", "y")])) else {
            return;
        };
        assert_eq!(
            patched,
            "<div data-rid=\"o\">🙂<b data-rid=\"i\">y</b></div>"
        );
    }

    #[test]
    fn raw_text_elements_hide_fake_elements_from_the_scanner() {
        for tag in [
            "textarea", "title", "xmp", "noscript", "iframe", "noembed", "noframes",
        ] {
            let html =
                format!("<{tag}><b data-rid='i'>fake</b></{tag}><p data-rid=\"real\">old</p>");
            assert_eq!(
                apply_data_rid_patches(&html, &[op("i", "new")]),
                Err(PrismError::RidNotFound("i".to_owned())),
                "{tag} content must not be scanned as markup"
            );
            // A real element after the raw-text element still patches.
            let Some(patched) = patched_ok(apply_data_rid_patches(&html, &[op("real", "new")]))
            else {
                continue;
            };
            assert!(
                patched.ends_with("<p data-rid=\"real\">new</p>"),
                "{tag}: {patched}"
            );
        }
        // `plaintext` never closes: everything after it is text.
        let html = "<plaintext><b data-rid='i'>fake</b>";
        assert_eq!(
            apply_data_rid_patches(html, &[op("i", "new")]),
            Err(PrismError::RidNotFound("i".to_owned()))
        );
    }

    #[test]
    fn empty_ops_leave_html_untouched() {
        let html = "<div>unchanged</div>";
        assert_eq!(apply_data_rid_patches(html, &[]).as_deref(), Ok(html));
    }

    #[test]
    fn valid_handshake_is_accepted() {
        let msg = CommentBridgeHandshake {
            nonce: "a-random-per-iframe-nonce".to_owned(),
            user_gesture_confirmed: true,
        };
        assert_eq!(
            verify_bridge_message("a-random-per-iframe-nonce", &msg),
            Ok(())
        );
    }

    #[test]
    fn spoofed_nonce_is_rejected() {
        let msg = CommentBridgeHandshake {
            nonce: "attacker-nonce".to_owned(),
            user_gesture_confirmed: true,
        };
        assert_eq!(
            verify_bridge_message("expected-nonce", &msg),
            Err(PrismError::NonceMismatch)
        );

        let long = CommentBridgeHandshake {
            nonce: "x".repeat(4096),
            user_gesture_confirmed: true,
        };
        assert_eq!(
            verify_bridge_message("x", &long),
            Err(PrismError::NonceMismatch),
            "length differences must also fail"
        );
    }

    #[test]
    fn missing_user_gesture_is_rejected() {
        let msg = CommentBridgeHandshake {
            nonce: "correct-nonce".to_owned(),
            user_gesture_confirmed: false,
        };
        assert_eq!(
            verify_bridge_message("correct-nonce", &msg),
            Err(PrismError::UserGestureRequired)
        );
    }

    #[test]
    fn empty_nonces_are_rejected() {
        let empty_msg = CommentBridgeHandshake {
            nonce: "".to_owned(),
            user_gesture_confirmed: true,
        };
        assert_eq!(
            verify_bridge_message("expected", &empty_msg),
            Err(PrismError::EmptyNonce)
        );
        let msg = CommentBridgeHandshake {
            nonce: "expected".to_owned(),
            user_gesture_confirmed: true,
        };
        assert_eq!(verify_bridge_message("", &msg), Err(PrismError::EmptyNonce));
    }

    #[test]
    fn handshake_json_is_camel_case_and_strict() {
        let msg = CommentBridgeHandshake {
            nonce: "n".to_owned(),
            user_gesture_confirmed: true,
        };
        let json = serde_json::to_value(&msg).unwrap_or_default();
        assert!(json.get("userGestureConfirmed").is_some());
        assert!(json.get("nonce").is_some());

        let strict = serde_json::from_value::<CommentBridgeHandshake>(serde_json::json!({
            "nonce": "n",
            "userGestureConfirmed": true,
            "extra": 1,
        }));
        assert!(strict.is_err(), "deny_unknown_fields must hold");
    }
}
