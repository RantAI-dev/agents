//! E01: every validation and evaluation case in the shared fixture files.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

use std::collections::BTreeMap;
use std::path::Path;

use agents_motion::ease::eval_ease;
use agents_motion::{Film, Fonts, Scene, ValidateOptions, validate_scene};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/fixtures")
        .join(name);
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

fn validate_value(scene: &Value, max_schema: u8) -> Result<Scene, String> {
    let bytes = serde_json::to_vec(scene).unwrap_or_default();
    validate_scene(&bytes, ValidateOptions { max_schema }).map_err(|err| err.code().to_owned())
}

fn check_number(expected: f64, actual: f64, path: &str) {
    assert!(
        (expected - actual).abs() <= 1e-6,
        "{path}: expected {expected}, got {actual}"
    );
}

fn check_expected(expected: &Value, actual: &Value, path: &str) {
    match (expected, actual) {
        (Value::Null, _) => {}
        (Value::Bool(e), Value::Bool(a)) => assert_eq!(e, a, "{path}"),
        (Value::Bool(_), _) => panic!("{path}: expected bool, got {actual:?}"),
        (Value::String(e), Value::String(a)) => assert_eq!(e, a, "{path}"),
        (Value::String(_), _) => panic!("{path}: expected string, got {actual:?}"),
        (Value::Number(e), Value::Number(a)) => {
            let ev = e.as_f64().unwrap_or(f64::NAN);
            let av = a.as_f64().unwrap_or(f64::NAN);
            check_number(ev, av, path);
        }
        (Value::Number(_), _) => panic!("{path}: expected number, got {actual:?}"),
        (Value::Array(expected_items), Value::Array(actual_items)) => {
            let unit_lookup = !expected_items.is_empty()
                && expected_items.iter().all(|item| item.get("unit").is_some());
            if unit_lookup {
                for item in expected_items {
                    let Some(unit) = item.get("unit").and_then(Value::as_u64) else {
                        continue;
                    };
                    let Some(matching) = actual_items.iter().find(|actual_item| {
                        actual_item
                            .get("unit")
                            .and_then(Value::as_u64)
                            .is_some_and(|value| value == unit)
                    }) else {
                        panic!("{path}: missing unit {unit}");
                    };
                    check_expected(item, matching, &format!("{path}[unit={unit}]"));
                }
            } else {
                assert_eq!(
                    expected_items.len(),
                    actual_items.len(),
                    "{path}: array length"
                );
                for (index, (e, a)) in expected_items.iter().zip(actual_items.iter()).enumerate() {
                    check_expected(e, a, &format!("{path}[{index}]"));
                }
            }
        }
        (Value::Array(_), _) => panic!("{path}: expected array, got {actual:?}"),
        (Value::Object(expected_map), Value::Object(actual_map)) => {
            for (key, expected_value) in expected_map {
                let Some(actual_value) = actual_map.get(key) else {
                    panic!("{path}: missing field {key} in {actual:?}");
                };
                check_expected(expected_value, actual_value, &format!("{path}.{key}"));
            }
        }
        (Value::Object(_), _) => panic!("{path}: expected object, got {actual:?}"),
    }
}

fn pose_json(film: &Film, frame: u32, layer: &str) -> Value {
    let pose = film
        .pose(frame, layer)
        .unwrap_or_else(|| panic!("no pose {layer}@{frame}"));
    serde_json::to_value(pose).unwrap_or(Value::Null)
}

#[test]
fn schema_1_fixture_validation_and_evaluation() {
    let doc = fixture("motion-scenes.json");
    let cases = doc
        .get("validation")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!cases.is_empty());
    for case in &cases {
        let name = case.get("name").and_then(Value::as_str).unwrap_or_default();
        let scene = case.get("scene").cloned().unwrap_or(Value::Null);
        let expected_valid = case.get("valid").and_then(Value::as_bool).unwrap_or(false);
        let result1 = validate_value(&scene, 1);
        let result2 = validate_value(&scene, 2);
        if name == "schema 2" {
            assert_eq!(result1, Err("schema_unsupported".to_owned()), "case {name}");
            assert!(
                result2.is_ok(),
                "case {name} under maxSchema 2: {result2:?}"
            );
            continue;
        }
        if expected_valid {
            assert!(result1.is_ok(), "case {name} max1: {result1:?}");
            assert!(result2.is_ok(), "case {name} max2: {result2:?}");
        } else {
            let code = case
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert_eq!(result1, Err(code.to_owned()), "case {name} max1");
            assert_eq!(result2, Err(code.to_owned()), "case {name} max2");
        }
    }
    let first_scene = cases
        .first()
        .and_then(|case| case.get("scene"))
        .cloned()
        .unwrap_or(Value::Null);
    let scene = serde_json::from_value::<Scene>(first_scene).unwrap_or_else(|_| unreachable!());
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).unwrap_or_else(|_| unreachable!());
    let eval_cases = doc
        .get("evaluate")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!eval_cases.is_empty());
    for case in &eval_cases {
        let layer = case
            .get("layer")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let frame = case.get("frame").and_then(Value::as_u64).unwrap_or(0) as u32;
        let expect = case.get("expect").cloned().unwrap_or(Value::Null);
        let actual = pose_json(&film, frame, layer);
        check_expected(&expect, &actual, layer);
    }
}

#[test]
fn schema_2_fixture_validation_evaluation_ease_transitions_hittest() {
    let doc = fixture("motion-scenes-v2.json");
    let validation = doc
        .get("validation")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!validation.is_empty());
    let mut scenes: BTreeMap<String, Scene> = BTreeMap::new();
    for case in &validation {
        let name = case.get("name").and_then(Value::as_str).unwrap_or_default();
        let scene_value = case.get("scene").cloned().unwrap_or(Value::Null);
        let expected_valid = case.get("valid").and_then(Value::as_bool).unwrap_or(false);
        let result = validate_value(&scene_value, 2);
        if expected_valid {
            let scene = serde_json::from_value::<Scene>(scene_value)
                .unwrap_or_else(|_| unreachable!("typed scene {name}"));
            scenes.insert(name.to_owned(), scene);
            assert!(result.is_ok(), "case {name}: {result:?}");
        } else {
            let code = case
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert_eq!(result, Err(code.to_owned()), "case {name}");
        }
    }
    let fonts = Fonts::packaged();
    let mut films: BTreeMap<String, Film> = BTreeMap::new();
    for (name, scene) in &scenes {
        let film =
            Film::prepare(scene.clone(), &fonts).unwrap_or_else(|_| unreachable!("prepare {name}"));
        films.insert(name.clone(), film);
    }
    let eval_cases = doc
        .get("evaluate")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!eval_cases.is_empty());
    for case in &eval_cases {
        let scene_name = case
            .get("scene")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let layer = case
            .get("layer")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let frame = case.get("frame").and_then(Value::as_u64).unwrap_or(0) as u32;
        let expect = case.get("expect").cloned().unwrap_or(Value::Null);
        let film = films
            .get(scene_name)
            .unwrap_or_else(|| panic!("missing scene {scene_name}"));
        let actual = pose_json(film, frame, layer);
        check_expected(&expect, &actual, &format!("{scene_name}.{layer}@{frame}"));
    }
    let ease_cases = doc
        .get("ease")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!ease_cases.is_empty());
    for case in &ease_cases {
        let ease: agents_motion::schema::Ease =
            serde_json::from_value(case.get("ease").cloned().unwrap_or(Value::Null))
                .unwrap_or_else(|_| unreachable!());
        let t = case.get("t").and_then(Value::as_f64).unwrap_or(0.0);
        let frames = case
            .get("segmentFrames")
            .and_then(Value::as_i64)
            .unwrap_or(30);
        let expected = case.get("expect").and_then(Value::as_f64).unwrap_or(0.0);
        let actual = eval_ease(&ease, t, frames);
        check_number(expected, actual, "ease");
    }
    let transition_cases = doc
        .get("transitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!transition_cases.is_empty());
    for case in &transition_cases {
        let scene_name = case
            .get("scene")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let frame = case.get("frame").and_then(Value::as_u64).unwrap_or(0) as u32;
        let expect = case.get("expect").cloned().unwrap_or(Value::Null);
        let film = films
            .get(scene_name)
            .unwrap_or_else(|| panic!("missing scene {scene_name}"));
        let actual = film.transition_at(frame);
        if expect.is_null() {
            assert!(
                actual.is_none(),
                "{scene_name}@{frame}: expected no transition"
            );
        } else {
            let value = actual
                .map(|info| serde_json::to_value(info).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            check_expected(&expect, &value, &format!("{scene_name}.transition@{frame}"));
        }
    }
    let hit_cases = doc
        .get("hitTest")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!hit_cases.is_empty());
    for case in &hit_cases {
        let scene_name = case
            .get("scene")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let frame = case.get("frame").and_then(Value::as_u64).unwrap_or(0) as u32;
        let point = case
            .get("point")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let x = point.first().and_then(Value::as_f64).unwrap_or(0.0);
        let y = point.get(1).and_then(Value::as_f64).unwrap_or(0.0);
        let expected: Vec<String> = case
            .get("expect")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let film = films
            .get(scene_name)
            .unwrap_or_else(|| panic!("missing scene {scene_name}"));
        let actual: Vec<String> = film
            .hit_test(frame, [x, y])
            .into_iter()
            .map(|hit| hit.layer_id)
            .collect();
        assert_eq!(actual, expected, "{scene_name} hitTest @{frame} ({x},{y})");
    }
}

#[test]
fn sola_fixture_validates_and_prepares() {
    let doc = fixture("motion-sola.json");
    let scene_value = doc.get("scene").cloned().unwrap_or(Value::Null);
    let scene = serde_json::from_value::<Scene>(scene_value).unwrap_or_else(|_| unreachable!());
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).unwrap_or_else(|_| unreachable!());
    assert_eq!(film.duration_frames(), 360);
}
