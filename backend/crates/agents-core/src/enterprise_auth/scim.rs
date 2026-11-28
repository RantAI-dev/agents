//! SCIM 2.0 PATCH validation and offboarding decision. Pure zero-I/O.

use agents_kernel::{FieldError, TenantId};

use super::invalid;

const MAX_JSON_DEPTH: usize = 64;

// ---------------------------------------------------------------------------
// SCIM 2.0 PATCH validation and offboarding decision.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ScimJson {
    Null,
    Bool(bool),
    Str(String),
    Num(String),
    Arr(Vec<ScimJson>),
    Obj(Vec<(String, ScimJson)>),
}

impl ScimJson {
    fn field(&self, name: &str) -> Option<&ScimJson> {
        match self {
            Self::Obj(entries) => entries
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[ScimJson]> {
        match self {
            Self::Arr(items) => Some(items),
            _ => None,
        }
    }
}

struct ScimJsonReader<'a> {
    source: &'a str,
    position: usize,
    depth: usize,
}

impl<'a> ScimJsonReader<'a> {
    fn tail(&self) -> &'a str {
        self.source.get(self.position..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.tail().chars().next()
    }

    fn bump(&mut self) {
        if let Some(character) = self.peek() {
            self.position += character.len_utf8();
        }
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), FieldError> {
        if self.peek() == Some(expected) {
            self.bump();
            Ok(())
        } else {
            Err(invalid(
                "body",
                "scim_invalid_json",
                "The SCIM PATCH body is not valid JSON.",
            ))
        }
    }

    fn literal(&mut self, word: &str, value: ScimJson) -> Result<ScimJson, FieldError> {
        if self.tail().starts_with(word) {
            self.position += word.len();
            Ok(value)
        } else {
            Err(invalid(
                "body",
                "scim_invalid_json",
                "The SCIM PATCH body is not valid JSON.",
            ))
        }
    }

    fn hex_digits(&mut self) -> Result<u32, FieldError> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|character| character.to_digit(16))
                .ok_or_else(|| {
                    invalid(
                        "body",
                        "scim_invalid_json",
                        "The SCIM PATCH body contains an invalid escape.",
                    )
                })?;
            self.bump();
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn string(&mut self) -> Result<String, FieldError> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let Some(character) = self.peek() else {
                return Err(invalid(
                    "body",
                    "scim_invalid_json",
                    "The SCIM PATCH body contains an unterminated string.",
                ));
            };
            match character {
                '"' => {
                    self.bump();
                    return Ok(out);
                }
                '\\' => {
                    self.bump();
                    let escaped = self.peek().ok_or_else(|| {
                        invalid(
                            "body",
                            "scim_invalid_json",
                            "The SCIM PATCH body contains an unterminated escape.",
                        )
                    })?;
                    self.bump();
                    match escaped {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut point = self.hex_digits()?;
                            if (0xD800..=0xDBFF).contains(&point) {
                                self.expect('\\')?;
                                self.expect('u')?;
                                let low = self.hex_digits()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(invalid(
                                        "body",
                                        "scim_invalid_json",
                                        "The SCIM PATCH body contains an invalid surrogate pair.",
                                    ));
                                }
                                point = 0x10000 + ((point - 0xD800) << 10) + (low - 0xDC00);
                            } else if (0xDC00..=0xDFFF).contains(&point) {
                                return Err(invalid(
                                    "body",
                                    "scim_invalid_json",
                                    "The SCIM PATCH body contains a lone surrogate.",
                                ));
                            }
                            let decoded = char::from_u32(point).ok_or_else(|| {
                                invalid(
                                    "body",
                                    "scim_invalid_json",
                                    "The SCIM PATCH body contains an invalid code point.",
                                )
                            })?;
                            out.push(decoded);
                        }
                        _ => {
                            return Err(invalid(
                                "body",
                                "scim_invalid_json",
                                "The SCIM PATCH body contains an unsupported escape.",
                            ));
                        }
                    }
                }
                control if control.is_control() => {
                    return Err(invalid(
                        "body",
                        "scim_invalid_json",
                        "The SCIM PATCH body contains an unescaped control character.",
                    ));
                }
                other => {
                    out.push(other);
                    self.bump();
                }
            }
        }
    }

    fn number(&mut self) -> Result<ScimJson, FieldError> {
        let start = self.position;
        if self.peek() == Some('-') {
            self.bump();
        }
        let mut digits = 0;
        while self
            .peek()
            .is_some_and(|character| character.is_ascii_digit())
        {
            self.bump();
            digits += 1;
        }
        if digits == 0 {
            return Err(invalid(
                "body",
                "scim_invalid_json",
                "The SCIM PATCH body contains an invalid number.",
            ));
        }
        if self.peek() == Some('.') {
            self.bump();
            let mut fraction = 0;
            while self
                .peek()
                .is_some_and(|character| character.is_ascii_digit())
            {
                self.bump();
                fraction += 1;
            }
            if fraction == 0 {
                return Err(invalid(
                    "body",
                    "scim_invalid_json",
                    "The SCIM PATCH body contains an invalid number.",
                ));
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let mut exponent = 0;
            while self
                .peek()
                .is_some_and(|character| character.is_ascii_digit())
            {
                self.bump();
                exponent += 1;
            }
            if exponent == 0 {
                return Err(invalid(
                    "body",
                    "scim_invalid_json",
                    "The SCIM PATCH body contains an invalid number.",
                ));
            }
        }
        Ok(ScimJson::Num(
            self.source
                .get(start..self.position)
                .unwrap_or("")
                .to_owned(),
        ))
    }

    fn array(&mut self) -> Result<ScimJson, FieldError> {
        self.expect('[')?;
        self.skip_whitespace();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(ScimJson::Arr(items));
        }
        loop {
            self.skip_whitespace();
            items.push(self.value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(']') => {
                    self.bump();
                    return Ok(ScimJson::Arr(items));
                }
                Some(',') => self.bump(),
                _ => {
                    return Err(invalid(
                        "body",
                        "scim_invalid_json",
                        "The SCIM PATCH body contains a malformed array.",
                    ));
                }
            }
        }
    }

    fn object(&mut self) -> Result<ScimJson, FieldError> {
        self.expect('{')?;
        self.skip_whitespace();
        let mut entries: Vec<(String, ScimJson)> = Vec::new();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(ScimJson::Obj(entries));
        }
        loop {
            self.skip_whitespace();
            let key = self.string()?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                return Err(invalid(
                    "body",
                    "scim_duplicate_key",
                    "The SCIM PATCH body contains a duplicate member.",
                ));
            }
            self.skip_whitespace();
            self.expect(':')?;
            self.skip_whitespace();
            let value = self.value()?;
            entries.push((key, value));
            self.skip_whitespace();
            match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(ScimJson::Obj(entries));
                }
                Some(',') => self.bump(),
                _ => {
                    return Err(invalid(
                        "body",
                        "scim_invalid_json",
                        "The SCIM PATCH body contains a malformed object.",
                    ));
                }
            }
        }
    }

    fn value_inner(&mut self) -> Result<ScimJson, FieldError> {
        match self.peek() {
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => self.string().map(ScimJson::Str),
            Some('t') => self.literal("true", ScimJson::Bool(true)),
            Some('f') => self.literal("false", ScimJson::Bool(false)),
            Some('n') => self.literal("null", ScimJson::Null),
            Some('-') | Some('0'..='9') => self.number(),
            _ => Err(invalid(
                "body",
                "scim_invalid_json",
                "The SCIM PATCH body is not valid JSON.",
            )),
        }
    }

    fn value(&mut self) -> Result<ScimJson, FieldError> {
        self.skip_whitespace();
        if self.depth >= MAX_JSON_DEPTH {
            return Err(invalid(
                "body",
                "scim_invalid_json",
                "The SCIM PATCH body is nested too deeply.",
            ));
        }
        self.depth += 1;
        let result = self.value_inner();
        self.depth -= 1;
        result
    }
}

fn parse_scim_json(source: &str) -> Result<ScimJson, FieldError> {
    let mut reader = ScimJsonReader {
        source,
        position: 0,
        depth: 0,
    };
    reader.skip_whitespace();
    let document = reader.value()?;
    reader.skip_whitespace();
    if reader.position != reader.source.len() {
        return Err(invalid(
            "body",
            "scim_invalid_json",
            "The SCIM PATCH body has trailing data.",
        ));
    }
    Ok(document)
}

/// Only these SCIM attributes may be changed by a PATCH request. Privilege-bearing fields such as
/// `entitlements`, `groups`, and `roles` are deliberately excluded.
const ALLOWED_SCIM_PATHS: &[&str] = &[
    "active",
    "externalId",
    "userName",
    "displayName",
    "nickName",
    "name",
    "title",
    "userType",
    "emails",
    "phoneNumbers",
    "addresses",
];

fn base_path(path: &str) -> &str {
    path.split('[')
        .next()
        .unwrap_or(path)
        .split('.')
        .next()
        .unwrap_or(path)
}

fn is_allowed_path(path: &str) -> bool {
    ALLOWED_SCIM_PATHS.contains(&base_path(path))
}

fn is_email_path(path: &str) -> bool {
    base_path(path) == "emails"
}

fn looks_like_email(value: &str) -> bool {
    let Some((local, domain)) = value.trim().split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.len() > 2
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn validate_scim_value(value: &ScimJson, require_email: bool) -> Result<(), FieldError> {
    match value {
        ScimJson::Str(text) => {
            if text.trim().is_empty() {
                return Err(invalid(
                    "value",
                    "scim_empty_value",
                    "A SCIM value must not be empty.",
                ));
            }
            if require_email && !looks_like_email(text) {
                return Err(invalid(
                    "value",
                    "scim_invalid_email",
                    "A SCIM email value is not a valid address.",
                ));
            }
            Ok(())
        }
        ScimJson::Arr(items) => {
            for item in items {
                validate_scim_value(item, require_email)?;
            }
            Ok(())
        }
        ScimJson::Obj(entries) => {
            for (key, nested) in entries {
                if !matches!(
                    key.as_str(),
                    "value"
                        | "type"
                        | "primary"
                        | "display"
                        | "ref"
                        | "externalId"
                        | "emails"
                        | "active"
                ) {
                    return Err(invalid(
                        "path",
                        "scim_path_not_allowed",
                        "The SCIM patch changes a field that is not allowed.",
                    ));
                }
                validate_scim_value(nested, require_email || key == "emails")?;
            }
            Ok(())
        }
        ScimJson::Bool(_) | ScimJson::Null | ScimJson::Num(_) => Ok(()),
    }
}

pub struct ScimPatchRequest<'a> {
    /// Tenant encoded in the SCIM bearer token (resolved by `agents-auth` before this call).
    pub token_tenant_id: TenantId,
    /// Tenant of the user being provisioned or offboarded.
    pub target_tenant_id: TenantId,
    pub body: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScimAction {
    Offboard {
        bump_authz_epoch: bool,
        revoke_sessions: bool,
        revoke_push_devices: bool,
        revoke_delegated_mcp: bool,
    },
    UpdateProfile,
}

/// Validates a SCIM PATCH body and decides whether a full offboarding fan-out is required.
pub fn validate_scim_patch(request: ScimPatchRequest<'_>) -> Result<ScimAction, FieldError> {
    if request.token_tenant_id != request.target_tenant_id {
        return Err(invalid(
            "targetTenantId",
            "scim_cross_tenant_denied",
            "A SCIM token may only modify users in its own tenant.",
        ));
    }
    let document = parse_scim_json(request.body)?;
    let operations = document
        .field("Operations")
        .and_then(ScimJson::as_array)
        .ok_or_else(|| {
            invalid(
                "Operations",
                "scim_operations_missing",
                "A SCIM PATCH request requires an Operations array.",
            )
        })?;
    if operations.is_empty() {
        return Err(invalid(
            "Operations",
            "scim_operations_missing",
            "A SCIM PATCH request requires at least one operation.",
        ));
    }

    let mut offboard = false;
    for operation in operations {
        if !matches!(operation, ScimJson::Obj(_)) {
            return Err(invalid(
                "Operations",
                "scim_invalid_operation",
                "Each SCIM operation must be an object.",
            ));
        }
        let op = operation
            .field("op")
            .and_then(ScimJson::as_str)
            .ok_or_else(|| {
                invalid(
                    "op",
                    "scim_invalid_operation",
                    "Each SCIM operation needs an op.",
                )
            })?;
        if !matches!(op, "add" | "replace" | "remove") {
            return Err(invalid(
                "op",
                "scim_invalid_operation",
                "The SCIM operation is not supported.",
            ));
        }
        let path = operation
            .field("path")
            .and_then(ScimJson::as_str)
            .unwrap_or_default();
        if !path.is_empty() && !is_allowed_path(path) {
            return Err(invalid(
                "path",
                "scim_path_not_allowed",
                "The SCIM patch changes a field that is not allowed.",
            ));
        }
        let is_active_path = path == "active" || path.ends_with(".active");
        if is_active_path && op == "remove" {
            return Err(invalid(
                "path",
                "scim_active_not_boolean",
                "The active flag must be set with a boolean value.",
            ));
        }

        if is_active_path {
            match operation.field("value") {
                Some(ScimJson::Bool(false)) => offboard = true,
                Some(ScimJson::Bool(true)) => {}
                _ => {
                    return Err(invalid(
                        "value",
                        "scim_active_not_boolean",
                        "The active flag must be a boolean value.",
                    ));
                }
            }
            continue;
        }

        let Some(value) = operation.field("value") else {
            continue;
        };
        if path.is_empty() && !matches!(value, ScimJson::Obj(_)) {
            return Err(invalid(
                "path",
                "scim_path_required",
                "A non-object SCIM value requires a path.",
            ));
        }
        if let ScimJson::Obj(entries) = value {
            for (key, nested) in entries {
                if key == "active" || key.ends_with(".active") {
                    match nested {
                        ScimJson::Bool(false) => offboard = true,
                        ScimJson::Bool(true) => {}
                        _ => {
                            return Err(invalid(
                                "value",
                                "scim_active_not_boolean",
                                "The active flag must be a boolean value.",
                            ));
                        }
                    }
                } else if !is_allowed_path(key) {
                    return Err(invalid(
                        "path",
                        "scim_path_not_allowed",
                        "The SCIM patch changes a field that is not allowed.",
                    ));
                }
            }
        }
        validate_scim_value(value, is_email_path(path))?;
    }

    if offboard {
        Ok(ScimAction::Offboard {
            bump_authz_epoch: true,
            revoke_sessions: true,
            revoke_push_devices: true,
            revoke_delegated_mcp: true,
        })
    } else {
        Ok(ScimAction::UpdateProfile)
    }
}
