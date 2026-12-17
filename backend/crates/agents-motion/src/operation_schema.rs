//! Machine-readable operation allowlist schema shared by validation, prompts and tests (§11.14).

use std::sync::OnceLock;

use serde_json::{Map, Value, json};

/// Properties accepted by `replaceKeys`; `blur` is schema-2 only.
pub const REPLACE_KEYS_PROPERTIES: &[&str] = &[
    "translateX",
    "translateY",
    "scaleX",
    "scaleY",
    "rotation",
    "opacity",
    "blur",
];

/// Properties accepted by `replaceUnitKeys` on animated text layers.
pub const REPLACE_UNIT_PROPERTIES: &[&str] =
    &["translateX", "translateY", "scale", "rotation", "opacity"];

/// Properties accepted by `setStyle`, across every layer type.
pub const STYLE_PROPERTIES: &[&str] = &[
    "style.font",
    "style.size",
    "style.weight",
    "style.fill",
    "style.align",
    "style.lineHeight",
    "style.letterSpacing",
    "style.wrapWidth",
    "style.maxLines",
    "fill",
    "stroke",
    "radius",
    "fit",
    "crop",
    "blend",
    "shadow",
    "clip",
];

struct FieldDoc {
    name: &'static str,
    required: bool,
    kind: &'static str,
    allowed: &'static [&'static str],
    description: &'static str,
}

struct OperationDoc {
    name: &'static str,
    description: &'static str,
    approval: Option<&'static str>,
    fields: &'static [FieldDoc],
}

const fn field(
    name: &'static str,
    required: bool,
    kind: &'static str,
    allowed: &'static [&'static str],
    description: &'static str,
) -> FieldDoc {
    FieldDoc {
        name,
        required,
        kind,
        allowed,
        description,
    }
}

static OPERATIONS: &[OperationDoc] = &[
    OperationDoc {
        name: "replaceText",
        description: "Replace the text content of an existing text layer.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"replaceText\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing text layer id in sceneId.",
            ),
            field("text", true, "string", &[], "Replacement text string."),
        ],
    },
    OperationDoc {
        name: "replaceKeys",
        description: "Replace the whole keyframe list for one layer property. Use this to slow, speed, ease, retime or hold an entrance, exit or motion; send the complete replacement keys array, not only changed keys.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"replaceKeys\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing layer id in sceneId.",
            ),
            field(
                "property",
                true,
                "string",
                REPLACE_KEYS_PROPERTIES,
                "Layer property to key. \"blur\" requires a schema-2 scene. Values: translateX/translateY are px, scaleX/scaleY are factors (0 is forbidden on selectable layers), rotation is clockwise degrees, opacity is 0..1, blur is sigma px 0..64.",
            ),
            field(
                "keys",
                true,
                "array<key>",
                &[],
                "Complete replacement keyframe list (up to 128 key objects, frames strictly increasing inside the scene). Before the first key the first value holds; at and after the last key the last value holds.",
            ),
        ],
    },
    OperationDoc {
        name: "setStyle",
        description: "Set one style or appearance property on a layer. The allowed property and value shape depend on the layer type; see setStyleProperties in this schema.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"setStyle\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing layer id in sceneId.",
            ),
            field(
                "property",
                true,
                "string",
                STYLE_PROPERTIES,
                "Property name from setStyleProperties allowed for this layer type.",
            ),
            field(
                "value",
                true,
                "any",
                &[],
                "New value for property, using the exact shape in setStyleProperties (or null where a property allows clearing).",
            ),
        ],
    },
    OperationDoc {
        name: "replaceUnitKeys",
        description: "Replace the whole unit-animation keyframe list for one property of an animated text layer. Only for text layers; creates a default animate object if absent.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"replaceUnitKeys\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing text layer id in sceneId.",
            ),
            field(
                "property",
                true,
                "string",
                REPLACE_UNIT_PROPERTIES,
                "Unit property to key. translateX/translateY are px, scale is a uniform factor, rotation is clockwise degrees, opacity is 0..1.",
            ),
            field(
                "keys",
                true,
                "array<key>",
                &[],
                "Complete replacement keyframe list (up to 128 key objects, frames strictly increasing inside the scene).",
            ),
        ],
    },
    OperationDoc {
        name: "setTextAnimation",
        description: "Set or replace the whole text animation configuration on a text layer, or clear it with null.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"setTextAnimation\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing text layer id in sceneId.",
            ),
            field(
                "animate",
                true,
                "animate|null",
                &[],
                "Complete animation object (see types.animate), or null to remove text animation.",
            ),
        ],
    },
    OperationDoc {
        name: "setMask",
        description: "Set or replace a layer's alpha mask, or clear it with null.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"setMask\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing masked layer id in sceneId.",
            ),
            field(
                "mask",
                true,
                "mask|null",
                &[],
                "Complete mask object (see types.mask), or null to remove the mask. Source rules are in types.mask.",
            ),
        ],
    },
    OperationDoc {
        name: "setTransition",
        description: "Set or replace the incoming transition of a scene, or clear it with null. Any scene except the first; schema-2 scenes only.",
        approval: None,
        fields: &[
            field("op", true, "string", &[], "Literal \"setTransition\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing incoming scene id (not the first scene).",
            ),
            field(
                "transition",
                true,
                "transition|null",
                &[],
                "Complete transition object (see types.transition), or null to remove it.",
            ),
        ],
    },
    OperationDoc {
        name: "setParent",
        description: "Reparent a layer under an existing group layer, or clear its parent with null. The new parent must be a group declared earlier in the same scene.",
        approval: Some("allowReparenting"),
        fields: &[
            field("op", true, "string", &[], "Literal \"setParent\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "layerId",
                true,
                "string",
                &[],
                "Existing layer id in sceneId.",
            ),
            field(
                "parent",
                true,
                "string|null",
                &[],
                "Existing group layer id declared earlier in sceneId, or null to clear the parent.",
            ),
        ],
    },
    OperationDoc {
        name: "replaceApprovedAsset",
        description: "Replace an asset referenced by the film with an approved, authorized workspace file. Requires explicit approval.",
        approval: Some("allowAssetReplacement"),
        fields: &[
            field(
                "op",
                true,
                "string",
                &[],
                "Literal \"replaceApprovedAsset\".",
            ),
            field(
                "assetId",
                true,
                "string",
                &[],
                "Existing asset id from proposal context assets[].id.",
            ),
            field(
                "fileId",
                true,
                "string",
                &[],
                "Authorized workspace file UUID for the replacement asset.",
            ),
            field(
                "hash",
                true,
                "string",
                &[],
                "Replacement asset SHA-256 identity string.",
            ),
            field(
                "mime",
                true,
                "string",
                &["image/png", "image/jpeg", "image/webp"],
                "Replacement asset MIME type.",
            ),
            field(
                "bytes",
                true,
                "integer",
                &[],
                "Replacement file size in bytes.",
            ),
            field(
                "width",
                true,
                "integer",
                &[],
                "Replacement decoded image width in pixels.",
            ),
            field(
                "height",
                true,
                "integer",
                &[],
                "Replacement decoded image height in pixels.",
            ),
        ],
    },
    OperationDoc {
        name: "setShotDuration",
        description: "Change one scene's duration in frames, shifting later scenes to keep the film contiguous. Requires explicit approval.",
        approval: Some("allowDurationChange"),
        fields: &[
            field("op", true, "string", &[], "Literal \"setShotDuration\"."),
            field(
                "sceneId",
                true,
                "string",
                &[],
                "Existing scene id from proposal context shots[].id.",
            ),
            field(
                "durationFrames",
                true,
                "integer",
                &[],
                "New scene duration in frames; the film must stay 90..=1800 frames.",
            ),
        ],
    },
];

fn set_style_properties() -> Value {
    json!({
        "text": {
            "style.font": "string: brand-sans | brand-serif | brand-mono (schema 2; free font string in schema 1)",
            "style.size": "number: 4..1000 in schema 2 (> 0 in schema 1)",
            "style.weight": "integer: 100..900 in steps of 100 in schema 2 (> 0 in schema 1)",
            "style.fill": "paint (see types.paint)",
            "style.align": "string: left | center | right",
            "style.lineHeight": "number: 0.5..4 (multiple of font size)",
            "style.letterSpacing": "number: -0.25*size..size px",
            "style.wrapWidth": "number: (0, box width] px",
            "style.maxLines": "integer: 1..64",
            "blend": "blend mode string or null",
            "shadow": "shadow object (types.shadow) or null"
        },
        "shape": {
            "fill": "paint (types.paint)",
            "stroke": "stroke object (types.stroke) or null",
            "radius": "number or [topLeft, topRight, bottomRight, bottomLeft], each 0..min(width,height)/2, or null",
            "blend": "blend mode string or null",
            "shadow": "shadow object (types.shadow) or null"
        },
        "image": {
            "fit": "string: cover | contain | fill",
            "crop": "[x, y, width, height] integer source pixels or null",
            "radius": "number or [topLeft, topRight, bottomRight, bottomLeft], each 0..min(width,height)/2, or null",
            "blend": "blend mode string or null",
            "shadow": "shadow object (types.shadow) or null"
        },
        "group": {
            "clip": "boolean",
            "blend": "blend mode string or null",
            "shadow": "shadow object (types.shadow) or null"
        },
        "blendModes": [
            "normal", "multiply", "screen", "overlay", "darken", "lighten",
            "colorDodge", "colorBurn", "hardLight", "softLight", "difference", "exclusion"
        ]
    })
}

fn shared_types() -> Value {
    json!({
        "key": {
            "description": "One keyframe object. No extra fields. frame is a scene-local integer with 0 <= frame < that scene's durationFrames; frames must increase strictly; at most 128 keys per property.",
            "fields": {
                "frame": {"type": "integer", "required": true},
                "value": {"type": "number", "required": true},
                "ease": {"type": "ease", "required": true}
            }
        },
        "ease": {
            "description": "An ease name string, or exactly one of the schema-2 object forms. Schema-1 scenes accept only the four names.",
            "oneOf": [
                {"type": "string", "enum": ["linear", "hold", "outCubic", "inOutCubic"]},
                {
                    "type": "object",
                    "exactKeys": ["cubicBezier"],
                    "cubicBezier": "[x1, y1, x2, y2] with x1, x2 in [0,1] and y1, y2 in [-5,5]"
                },
                {
                    "type": "object",
                    "exactKeys": ["spring"],
                    "spring": {"stiffness": "1..1000", "damping": "0.1..200", "mass": "0.1..10"}
                }
            ]
        },
        "paint": {
            "description": "A color string '#rrggbb' ('#rrggbbaa' allowed in schema 2), or a schema-2 gradient object.",
            "gradients": {
                "linear": {
                    "exactKeys": ["type", "from", "to", "stops"],
                    "type": "String value \"linear\"",
                    "from": "[x, y] box-space coordinates each in [-4,4]",
                    "to": "[x, y] box-space coordinates each in [-4,4], not equal to from",
                    "stops": "2..8 objects {\"offset\": number 0..1 non-decreasing, \"color\": '#rrggbb' or '#rrggbbaa'}"
                },
                "radial": {
                    "exactKeys": ["type", "center", "radius", "stops"],
                    "type": "String value \"radial\"",
                    "center": "[x, y] box-space coordinates each in [-4,4]",
                    "radius": "number in (0,4] in box units",
                    "stops": "2..8 objects {\"offset\": number 0..1 non-decreasing, \"color\": '#rrggbb' or '#rrggbbaa'}"
                }
            }
        },
        "stroke": {
            "allowedFields": ["color", "width", "join", "cap", "dash", "dashOffset"],
            "fields": {
                "color": "string '#rrggbb' or '#rrggbbaa'",
                "width": "number in (0,256] px",
                "join": "optional string: miter | round | bevel (default miter)",
                "cap": "optional string: butt | round | square (default butt)",
                "dash": "optional even array of 2..8 numbers, each in (0,4096] px",
                "dashOffset": "optional number 0..4096 px (default 0)"
            }
        },
        "shadow": {
            "fields": {
                "color": {"type": "string", "required": true, "description": "'#rrggbb' or '#rrggbbaa'"},
                "offsetX": {"type": "number", "required": true, "description": "-256..256 px"},
                "offsetY": {"type": "number", "required": true, "description": "-256..256 px"},
                "blur": {"type": "number", "required": true, "description": "0..64 px sigma"}
            }
        },
        "unitKeys": {
            "description": "Object holding optional key lists keyed by unit property: translateX, translateY, scale, rotation, opacity. No other keys.",
            "properties": {
                "translateX": "array<key> px",
                "translateY": "array<key> px",
                "scale": "array<key> uniform factor",
                "rotation": "array<key> clockwise degrees",
                "opacity": "array<key> 0..1"
            }
        },
        "animate": {
            "description": "Text layer animation config (schema 2, text layers only). No extra fields.",
            "fields": {
                "by": {"type": "string", "required": true, "enum": ["character", "word", "line"]},
                "stagger": {"type": "integer", "required": true, "description": "0..60 frames; at most 500 units for by=character|word"},
                "order": {"type": "string", "required": false, "enum": ["forward", "reverse"], "description": "Default forward."},
                "keys": {"type": "unitKeys", "required": false, "description": "Optional object whose keys are translateX, translateY, scale, rotation, opacity; each value is an array of key objects."}
            }
        },
        "mask": {
            "description": "No extra fields. layer must be a shape, text or image layer in the same scene, not the masked layer, an ancestor or descendant of it, not already masked and not itself a mask source.",
            "fields": {
                "layer": {"type": "string", "required": true, "description": "Existing mask source layer id in the same scene."},
                "mode": {"type": "string", "required": true, "enum": ["alpha", "alphaInverted"]}
            }
        },
        "transition": {
            "description": "Incoming scene transition (schema 2, not on the first scene). No extra fields.",
            "fields": {
                "type": {"type": "string", "required": true, "enum": ["fade", "slide", "wipe", "push"]},
                "direction": {"type": "string", "required": false, "enum": ["left", "right", "up", "down"], "description": "Required for slide/wipe/push; forbidden for fade."},
                "durationFrames": {"type": "integer", "required": true, "description": "1..min(60, scene durationFrames)."},
                "ease": {"type": "ease", "required": false, "description": "Any ease of types.ease except hold; default linear."}
            }
        }
    })
}

fn build_schema() -> Value {
    let mut operations = Map::new();
    for operation in OPERATIONS {
        let mut fields = Map::new();
        for field in operation.fields {
            let mut entry = Map::new();
            entry.insert("type".to_owned(), json!(field.kind));
            entry.insert("required".to_owned(), json!(field.required));
            if field.name == "op" {
                entry.insert("const".to_owned(), json!(operation.name));
            }
            if !field.allowed.is_empty() {
                entry.insert("enum".to_owned(), json!(field.allowed));
            }
            if !field.description.is_empty() {
                entry.insert("description".to_owned(), json!(field.description));
            }
            fields.insert(field.name.to_owned(), Value::Object(entry));
        }
        operations.insert(
            operation.name.to_owned(),
            json!({
                "description": operation.description,
                "requiresApproval": operation.approval,
                "fields": fields
            }),
        );
    }
    json!({
        "instructions": "Each entry in operations is one exact object: it must use only the fields listed for its op, include every field marked required, and match the type, enum and nested shapes here.",
        "allowedOperations": OPERATIONS.iter().map(|op| op.name).collect::<Vec<_>>(),
        "setStyleProperties": set_style_properties(),
        "types": shared_types(),
        "operations": operations
    })
}

static SCHEMA: OnceLock<Value> = OnceLock::new();

/// The operation allowlist schema for one source of truth, injected into model context.
#[must_use]
pub fn operation_schema() -> &'static Value {
    SCHEMA.get_or_init(build_schema)
}

/// Field names allowed on one operation, derived from the same definitions as the schema.
#[must_use]
pub fn operation_fields(name: &str) -> Option<Vec<&'static str>> {
    OPERATIONS
        .iter()
        .find(|operation| operation.name == name)
        .map(|operation| operation.fields.iter().map(|field| field.name).collect())
}

/// One complete worked reply: slowing a layer's entrance by replacing its translateY keys.
#[must_use]
pub fn worked_example() -> Value {
    json!({
        "task": "A reviewer asks to slow the HR card's entrance because it arrives too fast.",
        "reply": {
            "operations": [{
                "op": "replaceKeys",
                "sceneId": "reveal",
                "layerId": "hr_card",
                "property": "translateY",
                "keys": [
                    {"frame": 0, "value": 40, "ease": "outCubic"},
                    {"frame": 36, "value": 0, "ease": "hold"}
                ]
            }],
            "outcomes": [{
                "rootId": "<selected rootId from proposal context>",
                "result": "addressed",
                "summary": "Slowed the HR card entrance so it settles at frame 36 instead of frame 18."
            }]
        },
        "notes": "replaceKeys replaces the whole keys array. Use the real sceneId, layerId, property, values and selected rootId from the proposal context, and change only the frames/eases that slow the entrance."
    })
}
