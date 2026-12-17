//! E08: apply every §11.14 operation to valid and invalid targets.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use agents_motion::{Fonts, Operation, Scene, ValidateOptions, apply_operations, validate_scene};
use serde_json::{Value, json};

fn apply(
    fonts: &Fonts,
    scene: &Scene,
    value: Value,
) -> Result<agents_motion::Applied, agents_motion::MotionError> {
    let ops: Vec<Operation> = match value {
        Value::Array(items) => items
            .into_iter()
            .map(|item| {
                serde_json::from_value::<Operation>(item).unwrap_or_else(|_| unreachable!())
            })
            .collect(),
        single => {
            vec![serde_json::from_value::<Operation>(single).unwrap_or_else(|_| unreachable!())]
        }
    };
    apply_operations(scene, &ops, fonts)
}

fn kitchen_sink() -> Scene {
    let doc = common::fixture("motion-scenes-v2.json");
    let scene = doc
        .get("validation")
        .and_then(Value::as_array)
        .and_then(|cases| cases.first())
        .and_then(|case| case.get("scene"))
        .cloned()
        .unwrap_or(Value::Null);
    common::typed_scene(&scene)
}

fn validate_ok(scene: &Scene) {
    let bytes = serde_json::to_vec(scene).unwrap_or_default();
    assert!(
        validate_scene(&bytes, ValidateOptions { max_schema: 2 }).is_ok(),
        "result scene must validate"
    );
}

fn expect_error(scene: &Scene, fonts: &Fonts, op: Value, code: &str) {
    let before = scene.clone();
    let err = apply(fonts, scene, op).expect_err("operation must fail");
    assert_eq!(err.code(), code);
    assert_eq!(err.path(), "/operations/0");
    assert_eq!(
        scene, &before,
        "failed operations leave the original scene unchanged"
    );
}

#[test]
fn valid_allowlisted_operations_apply_and_report_affected_frames() {
    let fonts = Fonts::packaged();
    let base = kitchen_sink();

    let app = apply(
        &fonts,
        &base,
        json!({"op":"replaceText","sceneId":"intro","layerId":"card_title","text":"Hello, Sola."}),
    )
    .unwrap_or_else(|err| panic!("replaceText failed: {err}"));
    validate_ok(&app.scene);
    let layer = app.scene.scenes[0]
        .layers
        .iter()
        .find(|l| l.id == "card_title")
        .unwrap();
    assert_eq!(layer.text.as_deref(), Some("Hello, Sola."));
    assert_eq!(app.affected[0].frames, vec![[0, 60]]);
    assert_eq!(app.affected[0].layer_ids, vec!["card_title"]);

    let app = apply(
        &fonts,
        &base,
        json!({"op":"replaceKeys","sceneId":"intro","layerId":"card","property":"rotation",
               "keys":[{"frame":0,"value":0,"ease":"linear"},{"frame":30,"value":15,"ease":"hold"}]}),
    )
    .unwrap_or_else(|err| panic!("replaceKeys failed: {err}"));
    validate_ok(&app.scene);
    let card = app.scene.scenes[0]
        .layers
        .iter()
        .find(|l| l.id == "card")
        .unwrap();
    assert_eq!(
        card.keys
            .as_ref()
            .and_then(|k| k.rotation.as_ref())
            .map(Vec::len),
        Some(2)
    );
    assert!(app.affected[0].layer_ids.contains(&"card_title".to_owned()));
    assert!(app.affected[0].frames.contains(&[0, 60]));

    for op in [
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.size","value":64}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.fill","value":"#123456"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.font","value":"brand-serif"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.weight","value":700}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.align","value":"right"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.lineHeight","value":1.3}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.letterSpacing","value":1}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.wrapWidth","value":620}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.maxLines","value":3}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"fill","value":"#abcdef"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"stroke","value":{"color":"#112233","width":3}}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"radius","value":12}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"photo","property":"fit","value":"contain"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"photo","property":"crop","value":[0,0,800,1200]}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"photo","property":"radius","value":[4,4,4,4]}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card","property":"blend","value":"screen"}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card","property":"clip","value":false}),
        json!({"op":"setStyle","sceneId":"intro","layerId":"card","property":"shadow","value":null}),
    ] {
        let result = apply(&fonts, &base, op.clone()).unwrap_or_else(|err| panic!("{op}: {err}"));
        validate_ok(&result.scene);
        assert!(!result.affected.is_empty());
    }

    let app = apply(
        &fonts,
        &base,
        json!({"op":"replaceUnitKeys","sceneId":"intro","layerId":"card_title","property":"scale",
               "keys":[{"frame":0,"value":0.8,"ease":"linear"},{"frame":24,"value":1,"ease":"hold"}]}),
    )
    .unwrap_or_else(|err| panic!("replaceUnitKeys failed: {err}"));
    validate_ok(&app.scene);
    let app = apply(
        &fonts,
        &base,
        json!({"op":"setTextAnimation","sceneId":"intro","layerId":"card_title",
               "animate":{"by":"character","stagger":1,"keys":{"opacity":[{"frame":0,"value":0,"ease":"linear"},{"frame":10,"value":1,"ease":"hold"}]}}}),
    )
    .unwrap_or_else(|err| panic!("setTextAnimation failed: {err}"));
    validate_ok(&app.scene);
    let app = apply(
        &fonts,
        &base,
        json!({"op":"setTextAnimation","sceneId":"intro","layerId":"card_title","animate":null}),
    )
    .unwrap_or_else(|err| panic!("setTextAnimation null failed: {err}"));
    validate_ok(&app.scene);

    let app = apply(
        &fonts,
        &base,
        json!({"op":"setMask","sceneId":"intro","layerId":"photo","mask":null}),
    )
    .unwrap_or_else(|err| panic!("setMask null failed: {err}"));
    validate_ok(&app.scene);
    let app = apply(
        &fonts,
        &base,
        json!({"op":"setMask","sceneId":"intro","layerId":"photo","mask":{"layer":"photo_mask","mode":"alphaInverted"}}),
    )
    .unwrap_or_else(|err| panic!("setMask failed: {err}"));
    validate_ok(&app.scene);

    let app = apply(
        &fonts,
        &base,
        json!({"op":"setTransition","sceneId":"outro","transition":{"type":"slide","direction":"left","durationFrames":12}}),
    )
    .unwrap_or_else(|err| panic!("setTransition failed: {err}"));
    validate_ok(&app.scene);
    assert_eq!(app.affected[0].frames, vec![[60, 72]]);
    let app = apply(
        &fonts,
        &base,
        json!({"op":"setTransition","sceneId":"outro","transition":null}),
    )
    .unwrap_or_else(|err| panic!("setTransition null failed: {err}"));
    validate_ok(&app.scene);
    assert_eq!(app.affected[0].frames, vec![[60, 70]]);

    let app = apply(
        &fonts,
        &base,
        json!({"op":"setParent","sceneId":"intro","layerId":"badge_star","parent":"card"}),
    )
    .unwrap_or_else(|err| panic!("setParent failed: {err}"));
    validate_ok(&app.scene);
    let app = apply(
        &fonts,
        &base,
        json!({"op":"setParent","sceneId":"intro","layerId":"badge_star","parent":null}),
    )
    .unwrap_or_else(|err| panic!("setParent null failed: {err}"));
    validate_ok(&app.scene);

    let app = apply(
        &fonts,
        &base,
        json!({"op":"replaceApprovedAsset","assetId":"pack","fileId":"00000000-0000-4000-8000-000000000002",
               "hash":"sha256:bbbb","mime":"image/webp","bytes":4096,"width":800,"height":1200}),
    )
    .unwrap_or_else(|err| panic!("replaceApprovedAsset failed: {err}"));
    validate_ok(&app.scene);
    assert_eq!(app.scene.assets[0].mime, "image/webp");
    assert!(app.affected[0].frames.contains(&[0, 60]));

    let app = apply(
        &fonts,
        &base,
        json!({"op":"setShotDuration","sceneId":"intro","durationFrames":70}),
    )
    .unwrap_or_else(|err| panic!("setShotDuration failed: {err}"));
    validate_ok(&app.scene);
    assert_eq!(app.scene.scenes[0].duration_frames, 70);
    assert_eq!(app.scene.scenes[1].start_frame, 70);
    assert_eq!(app.scene.duration_frames, 130);
    assert_eq!(app.affected[0].frames, vec![[0, 130]]);
}

#[test]
fn invalid_operations_report_their_codes() {
    let fonts = Fonts::packaged();
    let base = kitchen_sink();
    let cases = vec![
        (
            json!({"op":"dropLayer","sceneId":"intro","layerId":"card"}),
            "unknown_operation",
        ),
        (
            json!({"op":"replaceText","sceneId":"missing","layerId":"card_title","text":"x"}),
            "invalid_id",
        ),
        (
            json!({"op":"replaceText","sceneId":"intro","layerId":"missing","text":"x"}),
            "invalid_id",
        ),
        (
            json!({"op":"replaceText","sceneId":"outro","layerId":"card_title","text":"x"}),
            "invalid_id",
        ),
        (
            json!({"op":"replaceText","sceneId":"intro","layerId":"card","text":"x"}),
            "unknown_field",
        ),
        (
            json!({"op":"replaceKeys","sceneId":"intro","layerId":"card","property":"skewX","keys":[]}),
            "unknown_property",
        ),
        (
            json!({"op":"replaceKeys","sceneId":"intro","layerId":"card","property":"opacity","keys":[{"frame":0,"value":2,"ease":"linear"}]}),
            "opacity_out_of_range",
        ),
        (
            json!({"op":"replaceKeys","sceneId":"intro","layerId":"card","property":"scaleX","keys":[{"frame":0,"value":0,"ease":"linear"}]}),
            "invalid_transform",
        ),
        (
            json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"radius","value":999}),
            "invalid_radius",
        ),
        (
            json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"fill","value":"red"}),
            "invalid_color",
        ),
        (
            json!({"op":"setStyle","sceneId":"intro","layerId":"card_title","property":"style.font","value":"Comic"}),
            "unknown_font",
        ),
        (
            json!({"op":"setStyle","sceneId":"intro","layerId":"card_face","property":"propertyUnknown","value":1}),
            "unknown_property",
        ),
        (
            json!({"op":"replaceUnitKeys","sceneId":"intro","layerId":"card_title","property":"skew","keys":[]}),
            "unknown_property",
        ),
        (
            json!({"op":"replaceUnitKeys","sceneId":"intro","layerId":"card_title","property":"opacity","keys":[{"frame":0,"value":1.5,"ease":"linear"}]}),
            "opacity_out_of_range",
        ),
        (
            json!({"op":"setTextAnimation","sceneId":"intro","layerId":"card_title","animate":{"by":"sentence","stagger":1,"keys":{}}}),
            "invalid_text_animation",
        ),
        (
            json!({"op":"setTextAnimation","sceneId":"intro","layerId":"card","animate":null}),
            "unknown_field",
        ),
        (
            json!({"op":"setMask","sceneId":"intro","layerId":"photo","mask":{"layer":"missing","mode":"alpha"}}),
            "invalid_mask",
        ),
        (
            json!({"op":"setMask","sceneId":"intro","layerId":"card","mask":{"layer":"photo_mask","mode":"alpha"}}),
            "invalid_mask",
        ),
        (
            json!({"op":"setTransition","sceneId":"intro","transition":{"type":"fade","durationFrames":5}}),
            "invalid_transition",
        ),
        (
            json!({"op":"setTransition","sceneId":"outro","transition":{"type":"fade","durationFrames":0}}),
            "invalid_transition",
        ),
        (
            json!({"op":"setTransition","sceneId":"outro","transition":{"type":"fade","durationFrames":61}}),
            "invalid_transition",
        ),
        (
            json!({"op":"setParent","sceneId":"intro","layerId":"card_title","parent":"card_face"}),
            "invalid_parent",
        ),
        (
            json!({"op":"setParent","sceneId":"intro","layerId":"card_title","parent":"card_title"}),
            "invalid_parent",
        ),
        (
            json!({"op":"replaceApprovedAsset","assetId":"missing","fileId":"f","hash":"h","mime":"image/png","bytes":1,"width":10,"height":10}),
            "invalid_id",
        ),
        (
            json!({"op":"replaceApprovedAsset","assetId":"pack","fileId":"f","hash":"h","mime":"image/svg+xml","bytes":1,"width":10,"height":10}),
            "asset_unsupported",
        ),
        (
            json!({"op":"setShotDuration","sceneId":"missing","durationFrames":90}),
            "invalid_id",
        ),
        (
            json!({"op":"setShotDuration","sceneId":"intro","durationFrames":10}),
            "duration_out_of_range",
        ),
        (
            json!({"op":"setShotDuration","sceneId":"intro","durationFrames":70.5}),
            "duration_out_of_range",
        ),
    ];
    for (op, code) in cases {
        expect_error(&base, &fonts, op, code);
    }
}

#[test]
fn operation_schema_and_worked_example_are_exact_and_apply() {
    let schema = agents_motion::operation_schema();
    let operations = schema
        .get("operations")
        .and_then(Value::as_object)
        .expect("schema has operations");
    let expected = [
        "replaceText",
        "replaceKeys",
        "setStyle",
        "replaceUnitKeys",
        "setTextAnimation",
        "setMask",
        "setTransition",
        "setParent",
        "replaceApprovedAsset",
        "setShotDuration",
    ];
    assert_eq!(operations.len(), expected.len());
    for name in expected {
        let fields = operations
            .get(name)
            .and_then(|op| op.get("fields"))
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("schema missing fields for {name}"));
        let mut documented: Vec<&str> = fields.keys().map(String::as_str).collect();
        documented.sort_unstable();
        let mut allowed = agents_motion::operation_fields(name).expect("operation fields");
        allowed.sort_unstable();
        assert_eq!(
            documented, allowed,
            "schema/validator fields drifted for {name}"
        );
        assert_eq!(
            fields
                .get("op")
                .and_then(|field| field.get("const"))
                .and_then(Value::as_str),
            Some(name),
            "op const for {name}"
        );
        assert_eq!(
            fields
                .get("op")
                .and_then(|field| field.get("required"))
                .and_then(Value::as_bool),
            Some(true),
            "op required for {name}"
        );
    }
    let fonts = Fonts::packaged();
    let base_value = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "hr_card", "type": "shape", "name": "HR card", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [100, 100, 400, 200],
                "shape": "rect", "fill": "#ff8a00",
                "keys": {"translateY": [
                    {"frame": 0, "value": 40, "ease": "outCubic"},
                    {"frame": 18, "value": 0, "ease": "hold"}
                ]}
            }]
        }]
    });
    let base = validate_scene(
        base_value.to_string().as_bytes(),
        ValidateOptions { max_schema: 2 },
    )
    .expect("base scene valid");
    let example = agents_motion::worked_example();
    let reply = example.get("reply").expect("worked example reply");
    let ops = reply
        .get("operations")
        .cloned()
        .expect("worked example operations");
    let applied = apply(&fonts, &base, ops).expect("worked example applies through engine");
    validate_ok(&applied.scene);
    let keys = applied.scene.scenes[0]
        .layers
        .iter()
        .find(|layer| layer.id == "hr_card")
        .and_then(|layer| layer.keys.as_ref())
        .and_then(|keys| keys.translate_y.as_ref())
        .expect("worked example replaced translateY keys");
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].frame, 0);
    assert_eq!(keys[1].frame, 36);
    assert_eq!(keys[1].value, 0.0);
    let outcomes = reply
        .get("outcomes")
        .and_then(Value::as_array)
        .expect("worked example outcomes");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].get("result").and_then(Value::as_str),
        Some("addressed")
    );
}

#[test]
fn invalid_operation_errors_name_the_field_or_property() {
    let fonts = Fonts::packaged();
    let base = kitchen_sink();
    let err = apply(
        &fonts,
        &base,
        json!({"op": "replaceKeys", "sceneId": "intro", "layerId": "card", "keys": []}),
    )
    .expect_err("missing property must fail");
    assert_eq!(err.code(), "unknown_field");
    assert_eq!(err.detail(), Some("property"));
    let err = apply(
        &fonts,
        &base,
        json!({"op": "replaceKeys", "sceneId": "intro", "layerId": "card", "property": "skewX", "keys": []}),
    )
    .expect_err("unknown property must fail");
    assert_eq!(err.code(), "unknown_property");
    assert_eq!(err.detail(), Some("skewX"));
}

#[test]
fn unbounded_duration_and_transition_operands_fail_before_overflow() {
    let fonts = Fonts::packaged();
    let base = kitchen_sink();
    let err = apply(
        &fonts,
        &base,
        json!({"op": "setShotDuration", "sceneId": "intro", "durationFrames": i64::MAX}),
    )
    .expect_err("overflowing duration must fail");
    assert_eq!(err.code(), "duration_out_of_range");
    assert_eq!(err.path(), "/operations/0");
    let err = apply(
        &fonts,
        &base,
        json!({"op": "setShotDuration", "sceneId": "intro", "durationFrames": i64::MIN + 1}),
    )
    .expect_err("underflowing duration must fail");
    assert_eq!(err.code(), "duration_out_of_range");
    let err = apply(
        &fonts,
        &base,
        json!({
            "op": "setTransition",
            "sceneId": "outro",
            "transition": {"type": "fade", "durationFrames": i64::MAX}
        }),
    )
    .expect_err("unbounded transition duration must fail");
    assert_eq!(err.code(), "invalid_transition");
    // Positive control: a bounded duration still applies exactly as before.
    let app = apply(
        &fonts,
        &base,
        json!({"op": "setShotDuration", "sceneId": "intro", "durationFrames": 70}),
    )
    .unwrap_or_else(|err| panic!("bounded duration failed: {err}"));
    validate_ok(&app.scene);
}

#[test]
fn affected_frames_are_normalized_to_the_candidates_final_timeline() {
    let fonts = Fonts::packaged();
    let scene_value = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 120, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [
            {
                "id": "intro", "name": "Intro", "startFrame": 0, "durationFrames": 60,
                "layers": [{
                    "id": "intro_title", "type": "text", "name": "Intro title", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 60, "box": [100, 100, 800, 200],
                    "text": "Intro", "style": {"font": "brand-sans", "size": 64,
                        "weight": 700, "fill": "#952311"}
                }]
            },
            {
                "id": "outro", "name": "Outro", "startFrame": 60, "durationFrames": 60,
                "layers": [{
                    "id": "outro_title", "type": "text", "name": "Outro title", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 60, "box": [100, 500, 800, 200],
                    "text": "Outro", "style": {"font": "brand-sans", "size": 64,
                        "weight": 700, "fill": "#952311"}
                }]
            }
        ]
    });
    let base = common::typed_scene(&scene_value);
    let ops = json!([
        {"op": "replaceText", "sceneId": "outro", "layerId": "outro_title", "text": "After"},
        {"op": "setShotDuration", "sceneId": "intro", "durationFrames": 90},
        {"op": "replaceText", "sceneId": "intro", "layerId": "intro_title", "text": "Before"}
    ]);
    let applied = apply(&fonts, &base, ops).unwrap_or_else(|err| panic!("apply failed: {err}"));
    assert_eq!(applied.scene.duration_frames, 150);
    assert_eq!(applied.scene.scenes[0].duration_frames, 90);
    assert_eq!(applied.scene.scenes[1].start_frame, 90);
    assert_eq!(applied.affected[0].frames, vec![[90, 150]]);
    assert_eq!(applied.affected[1].frames, vec![[0, 150]]);
    assert_eq!(applied.affected[2].frames, vec![[0, 60]]);
}
