//! Text, keyframe, animation and easing validation.

use serde_json::Value;

use super::coverage::{is_covered, normalize_text};
use super::validate::{
    Context, MAX_KEYS_PER_PROPERTY, MotionError, Obj, VResult, as_object, check_allowed,
    int_with_code, number_value, require_f64, require_str,
};
use super::validate_fields::validate_paint;

pub(super) fn validate_text(
    layer: &Obj,
    base: &str,
    context: &Context<'_>,
    scene_duration: i64,
) -> VResult<()> {
    let schema2 = context.schema == 2;
    let text = layer
        .get("text")
        .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/text")))?;
    let text = text
        .as_str()
        .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/text")))?;
    let style_value = layer
        .get("style")
        .ok_or_else(|| MotionError::new("unknown_field", format!("{base}/style")))?;
    let style_base = format!("{base}/style");
    let style = as_object(style_value, &style_base)?;
    let mut allowed = vec!["font", "size", "weight", "fill", "align"];
    if schema2 {
        allowed.extend(["lineHeight", "letterSpacing", "wrapWidth", "maxLines"]);
    }
    check_allowed(style, &allowed, &style_base)?;
    let font = require_str(style, "font", &style_base)?;
    if schema2 && !matches!(font, "brand-sans" | "brand-serif" | "brand-mono") {
        return Err(MotionError::new(
            "unknown_font",
            format!("{style_base}/font"),
        ));
    }
    let size = require_f64(style, "size", &style_base)?;
    if !size.is_finite() {
        return Err(MotionError::new(
            "unknown_field",
            format!("{style_base}/size"),
        ));
    }
    if schema2 {
        if !(4.0..=1000.0).contains(&size) {
            return Err(MotionError::new(
                "invalid_text",
                format!("{style_base}/size"),
            ));
        }
    } else if size <= 0.0 {
        return Err(MotionError::new(
            "unknown_field",
            format!("{style_base}/size"),
        ));
    }
    let weight = require_f64(style, "weight", &style_base)?;
    if !weight.is_finite() {
        return Err(MotionError::new(
            "unknown_field",
            format!("{style_base}/weight"),
        ));
    }
    if schema2 {
        let valid_weight = weight.fract() == 0.0
            && (100.0..=900.0).contains(&weight)
            && (weight / 100.0).fract() == 0.0;
        if !valid_weight {
            return Err(MotionError::new(
                "invalid_text",
                format!("{style_base}/weight"),
            ));
        }
    } else if weight <= 0.0 {
        return Err(MotionError::new(
            "unknown_field",
            format!("{style_base}/weight"),
        ));
    }
    let fill = style
        .get("fill")
        .ok_or_else(|| MotionError::new("unknown_field", format!("{style_base}/fill")))?;
    validate_paint(fill, context.schema, &format!("{style_base}/fill"))?;
    if let Some(align) = style.get("align") {
        let align = align
            .as_str()
            .ok_or_else(|| MotionError::new("unknown_field", format!("{style_base}/align")))?;
        if !matches!(align, "left" | "center" | "right") {
            return Err(MotionError::new(
                "unknown_field",
                format!("{style_base}/align"),
            ));
        }
    }
    let mut line_height = 1.12_f64;
    let mut letter_spacing = 0.0_f64;
    let box_width = layer
        .get("box")
        .and_then(Value::as_array)
        .and_then(|b| b.get(2))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let mut wrap_width = box_width;
    let mut max_lines = None;
    if schema2 {
        if let Some(value) = style.get("lineHeight") {
            line_height = number_value(value, &format!("{style_base}/lineHeight"))?;
            if !(0.5..=4.0).contains(&line_height) {
                return Err(MotionError::new(
                    "invalid_text",
                    format!("{style_base}/lineHeight"),
                ));
            }
        }
        if let Some(value) = style.get("letterSpacing") {
            letter_spacing = number_value(value, &format!("{style_base}/letterSpacing"))?;
            if !(-0.25 * size..=size).contains(&letter_spacing) {
                return Err(MotionError::new(
                    "invalid_text",
                    format!("{style_base}/letterSpacing"),
                ));
            }
        }
        if let Some(value) = style.get("wrapWidth") {
            wrap_width = number_value(value, &format!("{style_base}/wrapWidth"))?;
            if !(wrap_width > 0.0 && wrap_width <= box_width) {
                return Err(MotionError::new(
                    "invalid_text",
                    format!("{style_base}/wrapWidth"),
                ));
            }
        }
        if let Some(value) = style.get("maxLines") {
            let lines = int_with_code(value, "invalid_text", &format!("{style_base}/maxLines"))?;
            if !(1..=64).contains(&lines) {
                return Err(MotionError::new(
                    "invalid_text",
                    format!("{style_base}/maxLines"),
                ));
            }
            max_lines = Some(lines);
        }
        for ch in normalize_text(text).chars() {
            if !is_covered(ch) {
                return Err(MotionError::new(
                    "unsupported_glyph",
                    format!("{base}/text"),
                ));
            }
        }
    }
    if let Some(animate) = layer.get("animate") {
        validate_animate(
            animate,
            text,
            &format!("{base}/animate"),
            context.schema,
            scene_duration,
            max_lines,
        )?;
    }
    let _ = (line_height, letter_spacing, wrap_width);
    Ok(())
}

pub(super) fn validate_animate(
    value: &Value,
    text: &str,
    path: &str,
    schema: i64,
    scene_duration: i64,
    max_lines: Option<i64>,
) -> VResult<()> {
    if schema != 2 {
        return Err(MotionError::new("unknown_field", path));
    }
    let obj = as_object(value, path)?;
    check_allowed(obj, &["by", "stagger", "order", "keys"], path)?;
    let by = obj
        .get("by")
        .and_then(Value::as_str)
        .ok_or_else(|| MotionError::new("invalid_text_animation", format!("{path}/by")))?;
    if !matches!(by, "character" | "word" | "line") {
        return Err(MotionError::new(
            "invalid_text_animation",
            format!("{path}/by"),
        ));
    }
    let stagger_value = obj
        .get("stagger")
        .ok_or_else(|| MotionError::new("invalid_text_animation", format!("{path}/stagger")))?;
    if !stagger_value.is_number() && !stagger_value.is_string() {
        return Err(MotionError::new(
            "invalid_text_animation",
            format!("{path}/stagger"),
        ));
    }
    let stagger = int_with_code(
        stagger_value,
        "invalid_text_animation",
        &format!("{path}/stagger"),
    )?;
    if !(0..=60).contains(&stagger) {
        return Err(MotionError::new(
            "invalid_text_animation",
            format!("{path}/stagger"),
        ));
    }
    if let Some(order) = obj.get("order") {
        let order = order
            .as_str()
            .ok_or_else(|| MotionError::new("invalid_text_animation", format!("{path}/order")))?;
        if !matches!(order, "forward" | "reverse") {
            return Err(MotionError::new(
                "invalid_text_animation",
                format!("{path}/order"),
            ));
        }
    }
    if let Some(keys) = obj.get("keys") {
        validate_unit_keys(keys, &format!("{path}/keys"), scene_duration)?;
    }
    let normalized = normalize_text(text);
    let units = match by {
        "character" => normalized.chars().filter(|ch| !ch.is_whitespace()).count(),
        "word" => normalized.split_whitespace().count(),
        "line" => {
            let paragraphs = normalized.split('\n').count();
            max_lines
                .map(|limit| paragraphs.min(limit.max(0) as usize))
                .unwrap_or(paragraphs)
        }
        _ => 0,
    };
    if matches!(by, "character" | "word") && units > 500 {
        return Err(MotionError::new("invalid_text_animation", path));
    }
    Ok(())
}

pub(super) fn validate_unit_keys(value: &Value, path: &str, scene_duration: i64) -> VResult<()> {
    let obj = as_object(value, path)?;
    check_allowed(
        obj,
        &["translateX", "translateY", "scale", "rotation", "opacity"],
        path,
    )
    .map_err(|_| MotionError::new("unknown_property", path))?;
    for property in ["translateX", "translateY", "scale", "rotation", "opacity"] {
        let Some(keys) = obj.get(property) else {
            continue;
        };
        let property_path = format!("{path}/{property}");
        validate_key_list(
            keys,
            &property_path,
            2,
            scene_duration,
            true,
            key_value_kind(property),
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum KeyValueKind {
    Transform,
    Opacity,
    ScaleAxis,
    Blur,
}

fn key_value_kind(property: &str) -> KeyValueKind {
    match property {
        "opacity" => KeyValueKind::Opacity,
        "scaleX" | "scaleY" => KeyValueKind::ScaleAxis,
        "blur" => KeyValueKind::Blur,
        _ => KeyValueKind::Transform,
    }
}

pub(super) fn validate_keys(
    value: &Value,
    path: &str,
    schema: i64,
    scene_duration: i64,
    selectable: bool,
) -> VResult<bool> {
    let obj = as_object(value, path)?;
    let schema2 = schema == 2;
    let allowed: Vec<&str> = if schema2 {
        vec![
            "translateX",
            "translateY",
            "scaleX",
            "scaleY",
            "rotation",
            "opacity",
            "blur",
        ]
    } else {
        vec![
            "translateX",
            "translateY",
            "scaleX",
            "scaleY",
            "rotation",
            "opacity",
        ]
    };
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(MotionError::new(
                "unknown_property",
                format!("{path}/{key}"),
            ));
        }
    }
    let mut has_blur = false;
    for property in allowed {
        let Some(keys) = obj.get(property) else {
            continue;
        };
        if property == "blur" {
            has_blur = true;
        }
        validate_key_list(
            keys,
            &format!("{path}/{property}"),
            schema,
            scene_duration,
            selectable,
            key_value_kind(property),
        )?;
    }
    Ok(has_blur)
}

fn validate_key_list(
    value: &Value,
    path: &str,
    schema: i64,
    scene_duration: i64,
    selectable: bool,
    kind: KeyValueKind,
) -> VResult<()> {
    let keys = value
        .as_array()
        .ok_or_else(|| MotionError::new("unknown_field", path))?;
    if keys.len() > MAX_KEYS_PER_PROPERTY {
        return Err(MotionError::new("too_many_keys", path));
    }
    let mut previous_frame: Option<i64> = None;
    for (index, key_value) in keys.iter().enumerate() {
        let key_base = format!("{path}/{index}");
        let key = as_object(key_value, &key_base)?;
        check_allowed(key, &["frame", "value", "ease"], &key_base)?;
        let frame = match key.get("frame") {
            Some(Value::Number(number)) => number
                .as_i64()
                .ok_or_else(|| MotionError::new("unknown_field", format!("{key_base}/frame")))?,
            _ => {
                return Err(MotionError::new(
                    "unknown_field",
                    format!("{key_base}/frame"),
                ));
            }
        };
        if frame < 0 || frame >= scene_duration {
            return Err(MotionError::new(
                "layer_outside_scene",
                format!("{key_base}/frame"),
            ));
        }
        if previous_frame.is_some_and(|previous| frame <= previous) {
            return Err(MotionError::new(
                "keys_not_increasing",
                format!("{key_base}/frame"),
            ));
        }
        previous_frame = Some(frame);
        let value = match key.get("value") {
            Some(Value::Number(number)) => {
                number.as_f64().filter(|v| v.is_finite()).ok_or_else(|| {
                    MotionError::new("invalid_transform", format!("{key_base}/value"))
                })?
            }
            _ => {
                return Err(MotionError::new(
                    "unknown_field",
                    format!("{key_base}/value"),
                ));
            }
        };
        match kind {
            KeyValueKind::Opacity => {
                if !(0.0..=1.0).contains(&value) {
                    return Err(MotionError::new(
                        "opacity_out_of_range",
                        format!("{key_base}/value"),
                    ));
                }
            }
            KeyValueKind::Blur => {
                if !(0.0..=64.0).contains(&value) {
                    return Err(MotionError::new(
                        "invalid_effect",
                        format!("{key_base}/value"),
                    ));
                }
            }
            KeyValueKind::ScaleAxis => {
                if value == 0.0 && selectable {
                    return Err(MotionError::new(
                        "invalid_transform",
                        format!("{key_base}/value"),
                    ));
                }
            }
            KeyValueKind::Transform => {}
        }
        let ease = key
            .get("ease")
            .ok_or_else(|| MotionError::new("unknown_field", format!("{key_base}/ease")))?;
        validate_ease(ease, schema, &format!("{key_base}/ease"))?;
    }
    Ok(())
}

pub(super) fn validate_ease(value: &Value, schema: i64, path: &str) -> VResult<()> {
    if let Some(name) = value.as_str() {
        if !matches!(name, "linear" | "hold" | "outCubic" | "inOutCubic") {
            return Err(MotionError::new("unknown_ease", path));
        }
        return Ok(());
    }
    if schema != 2 {
        return Err(MotionError::new("unknown_field", path));
    }
    let obj = as_object(value, path)?;
    if obj.len() != 1 {
        return Err(MotionError::new("unknown_ease", path));
    }
    let Some((key, inner)) = obj.iter().next() else {
        return Err(MotionError::new("unknown_ease", path));
    };
    match key.as_str() {
        "cubicBezier" => {
            let items = inner
                .as_array()
                .ok_or_else(|| MotionError::new("invalid_ease", path))?;
            if items.len() != 4 {
                return Err(MotionError::new("invalid_ease", path));
            }
            let mut values = [0.0_f64; 4];
            for (slot, item) in values.iter_mut().zip(items.iter()) {
                *slot = item
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| MotionError::new("invalid_ease", path))?;
            }
            let x1 = values.first().copied().unwrap_or(0.0);
            let y1 = values.get(1).copied().unwrap_or(0.0);
            let x2 = values.get(2).copied().unwrap_or(0.0);
            let y2 = values.get(3).copied().unwrap_or(0.0);
            if !(0.0..=1.0).contains(&x1)
                || !(0.0..=1.0).contains(&x2)
                || !(-5.0..=5.0).contains(&y1)
                || !(-5.0..=5.0).contains(&y2)
            {
                return Err(MotionError::new("invalid_ease", path));
            }
            Ok(())
        }
        "spring" => {
            let spring =
                as_object(inner, path).map_err(|_| MotionError::new("invalid_ease", path))?;
            check_allowed(spring, &["stiffness", "damping", "mass"], path)
                .map_err(|_| MotionError::new("invalid_ease", path))?;
            let stiffness = spring
                .get("stiffness")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| MotionError::new("invalid_ease", path))?;
            let damping = spring
                .get("damping")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| MotionError::new("invalid_ease", path))?;
            let mass = spring
                .get("mass")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| MotionError::new("invalid_ease", path))?;
            if !(1.0..=1000.0).contains(&stiffness)
                || !(0.1..=200.0).contains(&damping)
                || !(0.1..=10.0).contains(&mass)
            {
                return Err(MotionError::new("invalid_ease", path));
            }
            Ok(())
        }
        _ => Err(MotionError::new("unknown_ease", path)),
    }
}
