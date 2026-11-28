//! SAML 2.0 structural anti-XSW verifier. Pure zero-I/O; cryptographic signature
//! verification stays in `agents-auth`, which owns the IdP certificates.

use std::collections::{BTreeMap, BTreeSet};

use agents_kernel::FieldError;
use chrono::{DateTime, Duration, Utc};

use super::invalid;

/// Maximum tolerated clock skew in either direction for SAML conditions.
const CLOCK_SKEW_SECONDS: i64 = 60;
const MAX_XML_DEPTH: usize = 64;

// ---------------------------------------------------------------------------
// Minimal, allocation-bounded XML reader (no external parser, zero I/O).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlAttribute {
    name: String,
    value: String,
}

#[derive(Debug, Clone)]
struct XmlNode {
    /// Namespace prefix removed; comparisons are case-sensitive as XML requires.
    name: String,
    attributes: Vec<XmlAttribute>,
    children: Vec<XmlNode>,
    text: String,
    has_comment: bool,
}

fn local_name(raw: &str) -> String {
    raw.trim().rsplit(':').next().unwrap_or_default().to_owned()
}

/// Decodes the five predefined XML entities and numeric character references. Any other entity
/// reference is rejected: it would have to come from a DTD, which is forbidden for SAML.
fn decode_xml_text(raw: &str) -> Result<String, FieldError> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(rest.get(..index).unwrap_or(""));
        rest = rest.get(index..).unwrap_or("");
        let Some(semicolon) = rest.find(';') else {
            break;
        };
        let entity = rest.get(1..semicolon).unwrap_or("");
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let digits = entity.get(2..).unwrap_or("");
                let point = u32::from_str_radix(digits, 16).map_err(|_| {
                    invalid(
                        "envelope",
                        "saml_entity_forbidden",
                        "The envelope contains an invalid entity.",
                    )
                })?;
                let character = char::from_u32(point).ok_or_else(|| {
                    invalid(
                        "envelope",
                        "saml_entity_forbidden",
                        "The envelope contains an invalid entity.",
                    )
                })?;
                out.push(character);
            }
            _ if entity.starts_with('#') => {
                let digits = entity.get(1..).unwrap_or("");
                let point = digits.parse::<u32>().map_err(|_| {
                    invalid(
                        "envelope",
                        "saml_entity_forbidden",
                        "The envelope contains an invalid entity.",
                    )
                })?;
                let character = char::from_u32(point).ok_or_else(|| {
                    invalid(
                        "envelope",
                        "saml_entity_forbidden",
                        "The envelope contains an invalid entity.",
                    )
                })?;
                out.push(character);
            }
            _ => {
                return Err(invalid(
                    "envelope",
                    "saml_entity_forbidden",
                    "The envelope contains an entity that is not predefined.",
                ));
            }
        }
        rest = rest.get(semicolon + 1..).unwrap_or("");
    }
    out.push_str(rest);
    Ok(out)
}

/// Finds the `>` that closes a start/end tag, ignoring `>` inside quoted attribute values.
fn find_tag_end(source: &str, start: usize) -> Result<usize, FieldError> {
    let tail = source.get(start..).unwrap_or("");
    let mut quote: Option<char> = None;
    for (offset, character) in tail.char_indices() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => {}
            None if character == '\'' || character == '"' => quote = Some(character),
            None if character == '>' => return Ok(start + offset),
            None => {}
        }
    }
    Err(invalid(
        "envelope",
        "saml_malformed_envelope",
        "The envelope contains an unterminated tag.",
    ))
}

/// Splits a start tag into its raw element name and its attribute source text.
fn split_start_tag(inner: &str) -> (&str, &str) {
    match inner.find(|character: char| character.is_whitespace()) {
        Some(index) => (
            inner.get(..index).unwrap_or(""),
            inner.get(index..).unwrap_or(""),
        ),
        None => (inner, ""),
    }
}

fn parse_attributes(source: &str) -> Result<Vec<XmlAttribute>, FieldError> {
    let bytes = source.as_bytes();
    let mut attributes = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let name_start = index;
        while bytes
            .get(index)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'=')
        {
            index += 1;
        }
        let name = source.get(name_start..index).unwrap_or("");
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        if bytes.get(index) != Some(&b'=') {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope contains a malformed attribute.",
            ));
        }
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        let quote = *bytes.get(index).ok_or_else(|| {
            invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope contains a malformed attribute.",
            )
        })?;
        if quote != b'\'' && quote != b'"' {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope contains an unquoted attribute value.",
            ));
        }
        index += 1;
        let value_start = index;
        while index < bytes.len() && bytes.get(index) != Some(&quote) {
            index += 1;
        }
        if index >= bytes.len() {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope contains an unterminated attribute value.",
            ));
        }
        let value = decode_xml_text(source.get(value_start..index).unwrap_or(""))?;
        index += 1;
        attributes.push(XmlAttribute {
            name: name.to_owned(),
            value,
        });
    }
    Ok(attributes)
}

struct XmlReader<'a> {
    source: &'a str,
    position: usize,
    stack: Vec<XmlNode>,
    roots: Vec<XmlNode>,
}

impl<'a> XmlReader<'a> {
    fn tail(&self) -> &'a str {
        self.source.get(self.position..).unwrap_or("")
    }

    fn add_text(&mut self, raw: &'a str) -> Result<(), FieldError> {
        if let Some(top) = self.stack.last_mut() {
            top.text.push_str(&decode_xml_text(raw)?);
        }
        Ok(())
    }

    fn attach(&mut self, node: XmlNode) {
        match self.stack.last_mut() {
            Some(parent) => parent.children.push(node),
            None => self.roots.push(node),
        }
    }

    fn close(&mut self, name: &str) -> Result<(), FieldError> {
        if !self.stack.last().is_some_and(|top| top.name == name) {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope has mismatched element tags.",
            ));
        }
        let node = self.stack.pop().ok_or_else(|| {
            invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope has an unmatched end tag.",
            )
        })?;
        self.attach(node);
        Ok(())
    }

    fn open(&mut self, node: XmlNode) -> Result<(), FieldError> {
        if self.stack.len() >= MAX_XML_DEPTH {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope is nested too deeply.",
            ));
        }
        self.stack.push(node);
        Ok(())
    }

    fn read(mut self) -> Result<Vec<XmlNode>, FieldError> {
        while self.position < self.source.len() {
            let open = match self.tail().find('<') {
                Some(offset) => self.position + offset,
                None => {
                    let tail = self.tail();
                    self.add_text(tail)?;
                    self.position = self.source.len();
                    break;
                }
            };
            let text = self.source.get(self.position..open).unwrap_or("");
            self.add_text(text)?;
            self.position = open;
            let tail = self.tail();

            if tail.starts_with("<!--") {
                let after = open + 4;
                let end = self
                    .source
                    .get(after..)
                    .and_then(|rest| rest.find("-->"))
                    .ok_or_else(|| {
                        invalid(
                            "envelope",
                            "saml_malformed_envelope",
                            "The envelope contains an unterminated comment.",
                        )
                    })?;
                if let Some(top) = self.stack.last_mut() {
                    top.has_comment = true;
                }
                self.position = after + end + 3;
                continue;
            }
            if tail.starts_with("<![CDATA[") {
                let after = open + 9;
                let end = self
                    .source
                    .get(after..)
                    .and_then(|rest| rest.find("]]>"))
                    .ok_or_else(|| {
                        invalid(
                            "envelope",
                            "saml_malformed_envelope",
                            "The envelope contains an unterminated CDATA section.",
                        )
                    })?;
                let cdata = self.source.get(after..after + end).unwrap_or("");
                if let Some(top) = self.stack.last_mut() {
                    top.text.push_str(cdata);
                }
                self.position = after + end + 3;
                continue;
            }
            if tail.starts_with("<?") {
                let end = self
                    .source
                    .get(open + 2..)
                    .and_then(|rest| rest.find("?>"))
                    .ok_or_else(|| {
                        invalid(
                            "envelope",
                            "saml_malformed_envelope",
                            "The envelope contains an unterminated processing instruction.",
                        )
                    })?;
                self.position = open + 2 + end + 2;
                continue;
            }
            if tail.starts_with("<!") {
                return Err(invalid(
                    "envelope",
                    "saml_dtd_forbidden",
                    "The envelope contains a declaration that is not allowed.",
                ));
            }

            let end = find_tag_end(self.source, open + 1)?;
            let inner = self.source.get(open + 1..end).unwrap_or("");
            self.position = end + 1;

            if let Some(rest) = inner.strip_prefix('/') {
                self.close(&local_name(rest))?;
                continue;
            }

            let self_closing = inner.trim_end().strip_suffix('/');
            let body = self_closing.unwrap_or(inner).trim();
            let (raw_name, attribute_source) = split_start_tag(body);
            let name = local_name(raw_name);
            if name.is_empty() {
                return Err(invalid(
                    "envelope",
                    "saml_malformed_envelope",
                    "The envelope contains an unnamed element.",
                ));
            }
            let attributes = parse_attributes(attribute_source)?;
            let node = XmlNode {
                name,
                attributes,
                children: Vec::new(),
                text: String::new(),
                has_comment: false,
            };
            if self_closing.is_some() {
                self.attach(node);
            } else {
                self.open(node)?;
            }
        }
        if !self.stack.is_empty() {
            return Err(invalid(
                "envelope",
                "saml_malformed_envelope",
                "The envelope contains unclosed elements.",
            ));
        }
        Ok(self.roots)
    }
}

fn parse_xml(source: &str) -> Result<Vec<XmlNode>, FieldError> {
    let lowered = source.to_ascii_lowercase();
    if lowered.contains("<!doctype") || lowered.contains("<!entity") {
        return Err(invalid(
            "envelope",
            "saml_dtd_forbidden",
            "A SAML envelope must not contain a DTD or entity declaration.",
        ));
    }
    XmlReader {
        source,
        position: 0,
        stack: Vec::new(),
        roots: Vec::new(),
    }
    .read()
}

fn collect_named<'a>(node: &'a XmlNode, name: &str, out: &mut Vec<&'a XmlNode>) {
    if node.name == name {
        out.push(node);
    }
    for child in &node.children {
        collect_named(child, name, out);
    }
}

fn descendants<'a>(node: &'a XmlNode, name: &str) -> Vec<&'a XmlNode> {
    let mut found = Vec::new();
    collect_named(node, name, &mut found);
    found
}

fn attribute<'a>(node: &'a XmlNode, name: &str) -> Option<&'a str> {
    node.attributes
        .iter()
        .find(|item| item.name == name)
        .map(|item| item.value.as_str())
}

fn node_text(node: &XmlNode) -> String {
    node.text.trim().to_owned()
}

fn contains_comment(node: &XmlNode) -> bool {
    node.has_comment || node.children.iter().any(contains_comment)
}

fn collect_ids<'a>(node: &'a XmlNode, out: &mut Vec<&'a str>) -> Result<(), FieldError> {
    let ids: Vec<&str> = node
        .attributes
        .iter()
        .filter(|item| item.name == "ID")
        .map(|item| item.value.as_str())
        .collect();
    if ids.len() > 1 {
        return Err(invalid(
            "ID",
            "saml_duplicate_id",
            "An element declares more than one ID attribute.",
        ));
    }
    if let Some(id) = ids.first() {
        if id.is_empty() {
            return Err(invalid(
                "ID",
                "saml_missing_id",
                "An ID attribute is empty.",
            ));
        }
        out.push(id);
    }
    for child in &node.children {
        collect_ids(child, out)?;
    }
    Ok(())
}

fn parse_saml_time(raw: &str) -> Result<DateTime<Utc>, FieldError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| {
            invalid(
                "Conditions",
                "saml_invalid_time",
                "A SAML condition time is not a valid RFC 3339 instant.",
            )
        })
}

// ---------------------------------------------------------------------------
// SAML 2.0 structural verifier.
// ---------------------------------------------------------------------------

/// Caller-supplied policy for one SAML assertion. `now` is injected so expiry is deterministic.
pub struct SamlVerificationInput<'a> {
    pub envelope: &'a str,
    pub expected_issuer: &'a str,
    pub expected_audience: &'a str,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSamlSubject {
    pub issuer: String,
    pub subject: String,
    pub attributes: BTreeMap<String, String>,
}

/// Verifies envelope structure and claims. This does **not** verify the XML signature itself;
/// the caller must do that with the IdP certificate only after this guard passes.
pub fn validate_saml_envelope(
    input: SamlVerificationInput<'_>,
) -> Result<VerifiedSamlSubject, FieldError> {
    let roots = parse_xml(input.envelope)?;
    let root = roots.first().ok_or_else(|| {
        invalid(
            "envelope",
            "saml_malformed_envelope",
            "The SAML envelope is empty.",
        )
    })?;
    if roots.len() != 1 || (root.name != "Response" && root.name != "Assertion") {
        return Err(invalid(
            "envelope",
            "saml_unexpected_root",
            "The SAML envelope must have a single Response or Assertion root.",
        ));
    }

    let mut assertions = Vec::new();
    collect_named(root, "Assertion", &mut assertions);
    if assertions.len() != 1 {
        return Err(invalid(
            "Assertion",
            "saml_assertion_count",
            "A SAML envelope must contain exactly one assertion.",
        ));
    }
    let assertion = assertions.first().ok_or_else(|| {
        invalid(
            "Assertion",
            "saml_assertion_count",
            "The assertion is missing.",
        )
    })?;
    let assertion_is_root = std::ptr::eq(*assertion, root);
    let assertion_is_child = root
        .children
        .iter()
        .any(|child| std::ptr::eq(child, *assertion));
    if !assertion_is_root && !(root.name == "Response" && assertion_is_child) {
        return Err(invalid(
            "Assertion",
            "saml_assertion_wrapped",
            "The assertion is not at the top level of the envelope.",
        ));
    }

    let mut ids = Vec::new();
    collect_ids(root, &mut ids)?;
    let mut seen_ids = BTreeSet::new();
    for id in ids {
        if !seen_ids.insert(id) {
            return Err(invalid(
                "ID",
                "saml_duplicate_id",
                "Two elements in the envelope share an ID.",
            ));
        }
    }

    let signatures = descendants(root, "Signature");
    if signatures.len() != 1 {
        return Err(invalid(
            "Signature",
            "saml_signature_count",
            "The SAML envelope must contain exactly one signature.",
        ));
    }
    let signature = signatures.first().ok_or_else(|| {
        invalid(
            "Signature",
            "saml_signature_count",
            "The signature is missing.",
        )
    })?;
    let signs_root = root
        .children
        .iter()
        .any(|child| std::ptr::eq(child, *signature));
    let signs_assertion = assertion
        .children
        .iter()
        .any(|child| std::ptr::eq(child, *signature));
    if !signs_root && !signs_assertion {
        return Err(invalid(
            "Signature",
            "saml_signature_detached",
            "The signature is not attached to the response or assertion.",
        ));
    }
    let references = descendants(signature, "Reference");
    if references.len() != 1 {
        return Err(invalid(
            "Reference",
            "saml_reference_count",
            "The signature must contain exactly one reference.",
        ));
    }
    let reference = references.first().ok_or_else(|| {
        invalid(
            "Reference",
            "saml_reference_count",
            "The reference is missing.",
        )
    })?;
    let uri = attribute(reference, "URI").ok_or_else(|| {
        invalid(
            "Reference",
            "saml_reference_missing",
            "The signature has no reference URI.",
        )
    })?;
    let referenced_id = uri.strip_prefix('#').ok_or_else(|| {
        invalid(
            "Reference",
            "saml_reference_mismatch",
            "The reference URI must be a same-document fragment.",
        )
    })?;
    let signed_element = if signs_root { root } else { *assertion };
    let signed_id = attribute(signed_element, "ID").ok_or_else(|| {
        invalid(
            "ID",
            "saml_missing_id",
            "The signed element has no ID attribute.",
        )
    })?;
    if referenced_id != signed_id {
        return Err(invalid(
            "Reference",
            "saml_reference_mismatch",
            "The signature does not cover the top-level element.",
        ));
    }

    let mut issuers = descendants(assertion, "Issuer");
    if issuers.is_empty() {
        issuers = descendants(root, "Issuer");
    }
    if issuers.len() != 1 {
        return Err(invalid(
            "Issuer",
            "saml_issuer_count",
            "The assertion must declare exactly one issuer.",
        ));
    }
    let issuer_node = issuers
        .first()
        .ok_or_else(|| invalid("Issuer", "saml_issuer_count", "The issuer is missing."))?;
    if contains_comment(issuer_node) {
        return Err(invalid(
            "Issuer",
            "saml_issuer_comment",
            "Comments are not allowed inside the issuer.",
        ));
    }
    let issuer = node_text(issuer_node);
    if issuer.is_empty() || issuer != input.expected_issuer {
        return Err(invalid(
            "Issuer",
            "saml_issuer_mismatch",
            "The assertion issuer does not match the configured identity provider.",
        ));
    }

    let audiences = descendants(assertion, "Audience");
    if audiences.is_empty() {
        return Err(invalid(
            "Audience",
            "saml_audience_missing",
            "The assertion has no audience restriction.",
        ));
    }
    for audience in &audiences {
        if contains_comment(audience) {
            return Err(invalid(
                "Audience",
                "saml_audience_comment",
                "Comments are not allowed inside an audience.",
            ));
        }
        if node_text(audience) != input.expected_audience {
            return Err(invalid(
                "Audience",
                "saml_audience_mismatch",
                "The assertion audience does not match this application.",
            ));
        }
    }

    let conditions = descendants(assertion, "Conditions");
    if conditions.len() != 1 {
        return Err(invalid(
            "Conditions",
            "saml_conditions_count",
            "The assertion must declare exactly one conditions element.",
        ));
    }
    let conditions = conditions.first().ok_or_else(|| {
        invalid(
            "Conditions",
            "saml_conditions_count",
            "Conditions are missing.",
        )
    })?;
    let not_before =
        parse_saml_time(attribute(conditions, "NotBefore").ok_or_else(|| {
            invalid("Conditions", "saml_invalid_time", "NotBefore is required.")
        })?)?;
    let not_on_or_after =
        parse_saml_time(attribute(conditions, "NotOnOrAfter").ok_or_else(|| {
            invalid(
                "Conditions",
                "saml_invalid_time",
                "NotOnOrAfter is required.",
            )
        })?)?;
    if not_before >= not_on_or_after {
        return Err(invalid(
            "Conditions",
            "saml_invalid_time",
            "The assertion validity window is empty.",
        ));
    }
    let skew = Duration::seconds(CLOCK_SKEW_SECONDS);
    if input.now + skew < not_before {
        return Err(invalid(
            "Conditions",
            "saml_not_yet_valid",
            "The assertion is not valid yet.",
        ));
    }
    if input.now >= not_on_or_after + skew {
        return Err(invalid(
            "Conditions",
            "saml_expired",
            "The assertion has expired.",
        ));
    }

    let name_ids = descendants(assertion, "NameID");
    if name_ids.len() != 1 {
        return Err(invalid(
            "NameID",
            "saml_name_id_count",
            "The assertion must declare exactly one NameID.",
        ));
    }
    let name_id = name_ids
        .first()
        .ok_or_else(|| invalid("NameID", "saml_name_id_count", "The NameID is missing."))?;
    if contains_comment(name_id) {
        return Err(invalid(
            "NameID",
            "saml_name_id_comment",
            "Comments are not allowed inside the NameID.",
        ));
    }
    let subject = node_text(name_id);
    if subject.is_empty() {
        return Err(invalid(
            "NameID",
            "saml_name_id_comment",
            "The NameID is empty.",
        ));
    }

    let mut attributes = BTreeMap::new();
    for claim in descendants(assertion, "Attribute") {
        let Some(name) = attribute(claim, "Name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let value = descendants(claim, "AttributeValue")
            .first()
            .map(|node| node_text(node))
            .unwrap_or_default();
        attributes.insert(name.to_owned(), value);
    }

    Ok(VerifiedSamlSubject {
        issuer,
        subject,
        attributes,
    })
}
