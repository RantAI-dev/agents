//! Field validation for paint, gradients, stroke, radius, shadow, mask, image and shape.

use serde_json::Value;

use super::types::Mask;
use super::validate::{
    BLEND_MODES, Context, MAX_PATH_BYTES, MotionError, Obj, PATH_CHARS, VResult, as_object,
    check_allowed, int_with_code, number_value, require_f64, require_str,
};

pub(super) fn validate_image(
    layer: &Obj,
    base: &str,
    context: &Context<'_>,
    box_rect: [f64; 4],
) -> VResult<()> {
    let asset = layer
        .get("asset")
        .and_then(Value::as_str)
        .ok_or_else(|| MotionError::new("asset_not_found", format!("{base}/asset")))?;
    let Some((width, height)) = context.assets.get(asset).copied() else {
        return Err(MotionError::new("asset_not_found", format!("{base}/asset")));
    };
    let schema2 = context.schema == 2;
    if let Some(fit) = layer.get("fit") {
        if !schema2 {
            return Err(MotionError::new("unknown_field", format!("{base}/fit")));
        }
        let fit = fit
            .as_str()
            .ok_or_else(|| MotionError::new("invalid_image", format!("{base}/fit")))?;
        if !matches!(fit, "cover" | "contain" | "fill") {
            return Err(MotionError::new("invalid_image", format!("{base}/fit")));
        }
    }
    if let Some(crop) = layer.get("crop") {
        if !schema2 {
            return Err(MotionError::new("unknown_field", format!("{base}/crop")));
        }
        let items = crop
            .as_array()
            .ok_or_else(|| MotionError::new("invalid_image", format!("{base}/crop")))?;
        if items.len() != 4 {
            return Err(MotionError::new("invalid_image", format!("{base}/crop")));
        }
        let mut values = [0_i64; 4];
        for (slot, item) in values.iter_mut().zip(items.iter()) {
            *slot = int_with_code(item, "invalid_image", &format!("{base}/crop"))?;
        }
        let x = values.first().copied().unwrap_or(0);
        let y = values.get(1).copied().unwrap_or(0);
        let w = values.get(2).copied().unwrap_or(0);
        let h = values.get(3).copied().unwrap_or(0);
        if x < 0
            || y < 0
            || w < 1
            || h < 1
            || x.saturating_add(w) > i64::from(width)
            || y.saturating_add(h) > i64::from(height)
        {
            return Err(MotionError::new("invalid_image", format!("{base}/crop")));
        }
    }
    if let Some(radius) = layer.get("radius") {
        validate_radius(radius, &format!("{base}/radius"), box_rect)?;
    }
    Ok(())
}

pub(super) fn validate_shape(
    layer: &Obj,
    base: &str,
    context: &Context<'_>,
    box_rect: [f64; 4],
) -> VResult<()> {
    let schema2 = context.schema == 2;
    let shape = layer
        .get("shape")
        .and_then(Value::as_str)
        .ok_or_else(|| MotionError::new("unknown_shape", format!("{base}/shape")))?;
    if !matches!(shape, "rect" | "ellipse" | "path") {
        return Err(MotionError::new("unknown_shape", format!("{base}/shape")));
    }
    if let Some(fill) = layer.get("fill") {
        validate_paint(fill, context.schema, &format!("{base}/fill"))?;
    }
    if let Some(stroke) = layer.get("stroke") {
        validate_stroke(stroke, &format!("{base}/stroke"))?;
    }
    if layer.get("fill").is_none() && layer.get("stroke").is_none() {
        return Err(MotionError::new("invalid_color", format!("{base}/fill")));
    }
    match shape {
        "path" => {
            let path = layer
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| MotionError::new("invalid_path", format!("{base}/path")))?;
            if !is_valid_svg_path(path) {
                return Err(MotionError::new("invalid_path", format!("{base}/path")));
            }
        }
        _ => {
            if layer.get("path").is_some() {
                return Err(MotionError::new("unknown_field", format!("{base}/path")));
            }
        }
    }
    if let Some(radius) = layer.get("radius") {
        if !schema2 || shape != "rect" {
            return Err(MotionError::new("unknown_field", format!("{base}/radius")));
        }
        validate_radius(radius, &format!("{base}/radius"), box_rect)?;
    }
    if let Some(stroke) = layer.get("stroke") {
        if !schema2 {
            return Err(MotionError::new("unknown_field", format!("{base}/stroke")));
        }
        let _ = stroke;
    }
    Ok(())
}

pub(super) fn validate_radius(value: &Value, path: &str, box_rect: [f64; 4]) -> VResult<()> {
    let width = box_rect.get(2).copied().unwrap_or(0.0);
    let height = box_rect.get(3).copied().unwrap_or(0.0);
    let limit = width.min(height) / 2.0;
    let corners: Vec<f64> = match value {
        Value::Number(_) => {
            let radius = number_value(value, path)?;
            if radius.fract() != 0.0 && !radius.is_finite() {
                return Err(MotionError::new("invalid_radius", path));
            }
            vec![radius]
        }
        Value::Array(items) => {
            if items.len() != 1 && items.len() != 4 {
                return Err(MotionError::new("invalid_radius", path));
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(number_value(item, path)?);
            }
            values
        }
        _ => return Err(MotionError::new("invalid_radius", path)),
    };
    for radius in corners {
        if !radius.is_finite() || radius < 0.0 || radius > limit {
            return Err(MotionError::new("invalid_radius", path));
        }
    }
    Ok(())
}

pub(super) fn validate_stroke(value: &Value, path: &str) -> VResult<()> {
    let obj = as_object(value, path)?;
    check_allowed(
        obj,
        &["color", "width", "join", "cap", "dash", "dashOffset"],
        path,
    )?;
    let color = require_str(obj, "color", path)?;
    if !is_color(color, true) {
        return Err(MotionError::new("invalid_color", format!("{path}/color")));
    }
    let width = require_f64(obj, "width", path)?;
    if !(width > 0.0 && width <= 256.0) {
        return Err(MotionError::new("invalid_stroke", format!("{path}/width")));
    }
    if let Some(join) = obj.get("join") {
        let join = join
            .as_str()
            .ok_or_else(|| MotionError::new("invalid_stroke", format!("{path}/join")))?;
        if !matches!(join, "miter" | "round" | "bevel") {
            return Err(MotionError::new("invalid_stroke", format!("{path}/join")));
        }
    }
    if let Some(cap) = obj.get("cap") {
        let cap = cap
            .as_str()
            .ok_or_else(|| MotionError::new("invalid_stroke", format!("{path}/cap")))?;
        if !matches!(cap, "butt" | "round" | "square") {
            return Err(MotionError::new("invalid_stroke", format!("{path}/cap")));
        }
    }
    if let Some(dash) = obj.get("dash") {
        let items = dash
            .as_array()
            .ok_or_else(|| MotionError::new("invalid_stroke", format!("{path}/dash")))?;
        if !(2..=8).contains(&items.len()) || items.len() % 2 != 0 {
            return Err(MotionError::new("invalid_stroke", format!("{path}/dash")));
        }
        for item in items {
            let length = number_value(item, &format!("{path}/dash"))?;
            if !(length > 0.0 && length <= 4096.0) {
                return Err(MotionError::new("invalid_stroke", format!("{path}/dash")));
            }
        }
    }
    if let Some(offset) = obj.get("dashOffset") {
        let offset = number_value(offset, &format!("{path}/dashOffset"))?;
        if !(0.0..=4096.0).contains(&offset) {
            return Err(MotionError::new(
                "invalid_stroke",
                format!("{path}/dashOffset"),
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_shadow(value: &Value, path: &str) -> VResult<()> {
    let obj = as_object(value, path)?;
    check_allowed(obj, &["color", "offsetX", "offsetY", "blur"], path)?;
    let color = require_str(obj, "color", path)?;
    if !is_color(color, true) {
        return Err(MotionError::new("invalid_color", format!("{path}/color")));
    }
    for field in ["offsetX", "offsetY"] {
        let v = require_f64(obj, field, path)?;
        if !(-256.0..=256.0).contains(&v) {
            return Err(MotionError::new(
                "invalid_effect",
                format!("{path}/{field}"),
            ));
        }
    }
    let blur = require_f64(obj, "blur", path)?;
    if !(0.0..=64.0).contains(&blur) {
        return Err(MotionError::new("invalid_effect", format!("{path}/blur")));
    }
    Ok(())
}

pub(super) fn validate_blend(value: &Value, path: &str) -> VResult<()> {
    let blend = value
        .as_str()
        .ok_or_else(|| MotionError::new("unknown_field", path))?;
    if !BLEND_MODES.contains(&blend) {
        return Err(MotionError::new("unknown_blend", path));
    }
    Ok(())
}

pub(super) fn validate_mask_shape(value: &Value, path: &str) -> VResult<Mask> {
    let obj = as_object(value, path)?;
    check_allowed(obj, &["layer", "mode"], path)?;
    let layer = require_str(obj, "layer", path)?.to_owned();
    let mode = require_str(obj, "mode", path)?;
    if !matches!(mode, "alpha" | "alphaInverted") {
        return Err(MotionError::new("invalid_mask", format!("{path}/mode")));
    }
    Ok(Mask {
        layer,
        mode: mode.to_owned(),
    })
}

pub(super) fn validate_paint(value: &Value, schema: i64, path: &str) -> VResult<()> {
    if let Some(color) = value.as_str() {
        if is_color(color, schema == 2) {
            return Ok(());
        }
        return Err(MotionError::new("invalid_color", path));
    }
    if schema != 2 {
        return Err(MotionError::new("unknown_field", path));
    }
    let obj = as_object(value, path)?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| MotionError::new("invalid_gradient", format!("{path}/type")))?;
    match kind {
        "linear" => {
            check_allowed(obj, &["type", "from", "to", "stops"], path)?;
            let from = validate_point(obj.get("from"), &format!("{path}/from"))?;
            let to = validate_point(obj.get("to"), &format!("{path}/to"))?;
            if from == to {
                return Err(MotionError::new("invalid_gradient", format!("{path}/to")));
            }
            validate_stops(obj.get("stops"), &format!("{path}/stops"))?;
        }
        "radial" => {
            check_allowed(obj, &["type", "center", "radius", "stops"], path)?;
            validate_point(obj.get("center"), &format!("{path}/center"))?;
            let radius = obj
                .get("radius")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| MotionError::new("invalid_gradient", format!("{path}/radius")))?;
            if !(radius > 0.0 && radius <= 4.0) {
                return Err(MotionError::new(
                    "invalid_gradient",
                    format!("{path}/radius"),
                ));
            }
            validate_stops(obj.get("stops"), &format!("{path}/stops"))?;
        }
        _ => return Err(MotionError::new("invalid_gradient", format!("{path}/type"))),
    }
    Ok(())
}

pub(super) fn validate_point(value: Option<&Value>, path: &str) -> VResult<[f64; 2]> {
    let value = value.ok_or_else(|| MotionError::new("unknown_field", path))?;
    let items = value
        .as_array()
        .ok_or_else(|| MotionError::new("invalid_gradient", path))?;
    if items.len() != 2 {
        return Err(MotionError::new("invalid_gradient", path));
    }
    let mut out = [0.0_f64; 2];
    for (slot, item) in out.iter_mut().zip(items.iter()) {
        let v = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| MotionError::new("invalid_gradient", path))?;
        if !(-4.0..=4.0).contains(&v) {
            return Err(MotionError::new("invalid_gradient", path));
        }
        *slot = v;
    }
    Ok(out)
}

pub(super) fn validate_stops(value: Option<&Value>, path: &str) -> VResult<()> {
    let value = value.ok_or_else(|| MotionError::new("unknown_field", path))?;
    let items = value
        .as_array()
        .ok_or_else(|| MotionError::new("invalid_gradient", path))?;
    if !(2..=8).contains(&items.len()) {
        return Err(MotionError::new("invalid_gradient", path));
    }
    let mut previous = -1.0_f64;
    for item in items {
        let stop = as_object(item, path)?;
        check_allowed(stop, &["offset", "color"], path)?;
        let offset = stop
            .get("offset")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or_else(|| MotionError::new("invalid_gradient", format!("{path}/offset")))?;
        if !(0.0..=1.0).contains(&offset) || offset < previous {
            return Err(MotionError::new(
                "invalid_gradient",
                format!("{path}/offset"),
            ));
        }
        previous = offset;
        let color = stop
            .get("color")
            .and_then(Value::as_str)
            .ok_or_else(|| MotionError::new("invalid_color", format!("{path}/color")))?;
        if !is_color(color, true) {
            return Err(MotionError::new("invalid_color", format!("{path}/color")));
        }
    }
    Ok(())
}

pub(super) fn is_color(value: &str, allow_alpha: bool) -> bool {
    let Some(hex) = value.strip_prefix('#') else {
        return false;
    };
    let len_ok = hex.len() == 6 || (allow_alpha && hex.len() == 8);
    len_ok && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn is_valid_svg_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PATH_BYTES
        && value.chars().all(|ch| {
            ch.is_ascii_digit()
                || matches!(ch, ' ' | ',' | '.' | '-' | 'e' | 'E')
                || PATH_CHARS.contains(ch)
        })
}
