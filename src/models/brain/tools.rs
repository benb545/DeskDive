//! Only complete function calls become control updates. No partial text or
//! provider-supplied sequence number can execute a desktop action.
use std::{sync::LazyLock, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{BrainEvent, Ctx, ModelError};
use crate::{
    control::{Action, ActionBlock, ControlError, ControlValidation, Envelope, Update},
    desktop::{MouseButton, NormPoint, Rect},
    models::Target,
    overlay::OverlayShape,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::models) enum FinishOnSuccess {
    #[default]
    Never,
    OnExecuted,
    OnConfirmed,
}

impl FinishOnSuccess {
    fn for_tool(name: &str) -> Self {
        match name {
            "annotate" | "circle" | "box" | "arrow" | "label" | "clear" | "key" | "text"
            | "move" => Self::OnExecuted,
            "click" | "drag" | "scroll" => Self::OnConfirmed,
            _ => Self::Never,
        }
    }
}

pub(in crate::models) fn declarations(motor: super::MotorMode) -> Vec<Value> {
    let coordinate = json!({"type":"number", "minimum":0, "maximum":1});
    let point = json!({
        "type":"object",
        "description":"Fraction of the screen from top left (0,0) to bottom right (1,1). Use [0,1] on each axis, never pixels or [0,1000].",
        "properties":{"x":coordinate,"y":coordinate},"required":["x","y"]
    });
    let string = json!({"type":"string"});
    let guidance = match motor {
        super::MotorMode::Grounded => {
            r#"Provide an object with a short query naming only the visible control label (2-4 words, e.g. Issues tab, without surrounding landmarks). A grounding model locates the target. Use query only, never coordinates."#
        }
        super::MotorMode::Direct => {
            r#"Use {"point":{"x":0.75,"y":0.2}} with normalized screen coordinates for a clearly visible target. Text grounding is unavailable."#
        }
        super::MotorMode::Unspecified => {
            r#"Choose exactly one. Prefer {"point":{"x":0.75,"y":0.2}} for visible controls. Use {"query":"button label"} only with a grounding model."#
        }
    };
    let target = if motor == super::MotorMode::Direct {
        json!({
            "type":"object",
            "description":format!("{guidance} If the requested control is absent, obscured or ambiguous, explain that without acting. Never guess its position."),
            "properties":{"point":point},
            "required":["point"]
        })
    } else if motor == super::MotorMode::Grounded {
        json!({
            "type":"object",
            "description":format!("{guidance} If the requested control is absent, obscured or ambiguous, explain that without acting. Never guess its position."),
            "properties":{"query":string}, "required":["query"], "additionalProperties":false
        })
    } else {
        json!({
            "type":"object",
            "description":format!("{guidance} If the requested control is absent, obscured or ambiguous, explain that without acting. Never guess its position."),
            "properties":{"query":string,"point":point}
        })
    };
    // Drawing geometry uses the same space as points: fractions of the screenshot.
    let rect = json!({
        "type":"object",
        "description":BOX_FORM,
        "properties":{
            "x":coordinate, "y":coordinate, "width":coordinate, "height":coordinate
        },
        "required":["x","y","width","height"]
    });
    let radius = json!({"type":"number","minimum":0,"maximum":1,"description":RADIUS_FORM});
    let function = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({"name":name,"description":description,"parameters":{
            "type":"object","properties":properties,"required":required
        }})
    };
    let drawing = |description: &str| {
        format!(
            "{description} Use at most one drawing tool call per turn. Use annotate for up to 16 shapes in one update."
        )
    };
    vec![
        function(
            "move",
            "Hover the pointer without clicking. Do not call move before click, drag, or scroll.",
            json!({"target":target}),
            &["target"],
        ),
        function(
            "click",
            "Move the pointer to a target and click it (defaults to one left click; no separate move call needed). After clicking, inspect the updated screenshot: if the requested change is now visible (even if verification reports uncertain), finish by replying briefly with no tool calls instead of clicking again.",
            json!({"target":target,
            "button":{"type":"string","enum":["left","middle","right"]},"count":{"type":"integer","minimum":1,"maximum":u8::MAX}}),
            &["target"],
        ),
        function(
            "drag",
            "Drag from one target to another. After acting, inspect the updated screenshot before repeating.",
            json!({"from":target,"to":target}),
            &["from", "to"],
        ),
        function(
            "scroll",
            "Scroll in whole mouse-wheel ticks. Positive scrolls up, negative scrolls down. Use 3 ticks for a small scroll or 8 for approximately one page. Use 1 to 20 ticks in either direction. Never use pixel distances. Inspect the updated screenshot before repeating.",
            json!({"target":target,"delta":{"type":"integer","minimum":-20,"maximum":20}}),
            &["target", "delta"],
        ),
        function(
            "key",
            r#"Press a key chord. Supply separate key names, e.g. ["Ctrl","L"]."#,
            json!({"chord":{"type":"array","items":string}}),
            &["chord"],
        ),
        function("text", "Type text", json!({"text":string}), &["text"]),
        function(
            "inspect",
            "Inspect the screen or target",
            json!({"target":target}),
            &[],
        ),
        function(
            "wait",
            "Wait for a whole number of milliseconds",
            json!({"ms":{"type":"integer","minimum":0}}),
            &["ms"],
        ),
        function(
            "stop",
            "Shut down and exit the DeskDive assistant session immediately. Never call stop to complete a normal user request; finish by responding to the user with no tool calls instead.",
            json!({}),
            &[],
        ),
        function(
            "circle",
            &drawing(
                "Draw a circle around a point. center is a point in [0,1]; radius is a fraction of the screenshot width.",
            ),
            json!({"center":point,"radius":radius}),
            &["center", "radius"],
        ),
        function(
            "box",
            &drawing(
                "Outline a rectangle. bounds are fractions of the screenshot, like points: x and y are the top left corner, width and height the size.",
            ),
            json!({"bounds":rect}),
            &["bounds"],
        ),
        function(
            "arrow",
            &drawing("Draw an arrow between points in [0,1]."),
            json!({"from":point,"to":point}),
            &["from", "to"],
        ),
        function(
            "label",
            &drawing("Place a text label at a point in [0,1]."),
            json!({"at":point,"text":string}),
            &["at", "text"],
        ),
        function(
            "annotate",
            "Draw up to 16 shapes in one update. Use at most one drawing tool call per turn. All geometry is fractions of the screenshot, like click points: points and box x, y, width and height in [0,1], circle radius as a fraction of the screenshot width. Never pixels.",
            json!({"shapes":{
                "type":"array",
                "description":"1 to 16 overlay shapes; each item supplies one of circle, box, arrow, or label.",
                "items":{"type":"object","properties":{
                    "circle":{"type":"object","properties":{
                        "center":point,"radius":radius
                    },"required":["center","radius"]},
                    "box":{"type":"object","properties":{"bounds":rect},"required":["bounds"]},
                    "arrow":{"type":"object","properties":{"from":point,"to":point},"required":["from","to"]},
                    "label":{"type":"object","properties":{"at":point,"text":string},"required":["at","text"]}
                }}
            }}),
            &["shapes"],
        ),
        function(
            "action_block",
            "When blocks are enabled, propose 1 to 3 sequential steps. Use exactly one action per item. A review stops the sequence.",
            json!({"steps":{"type":"array","minItems":1,"maxItems":ActionBlock::MAX_STEPS,
                "items":{"type":"object","additionalProperties":false,"properties":{
                    "move":{"type":"object","properties":{"target":target},"required":["target"]},
                    "click":{"type":"object","properties":{"target":target,
                        "button":{"type":"string","enum":["left","middle","right"]},
                        "count":{"type":"integer","minimum":1,"maximum":255}},
                        "required":["target"]},
                    "type_text":{"type":"object","properties":{"text":string},"required":["text"]},
                    "press_key":{"type":"object","properties":{"chord":{"type":"array","items":string,"minItems":1}},"required":["chord"]},
                    "scroll":{"type":"object","properties":{"target":target,"delta":{"type":"integer","minimum":-20,"maximum":20}},"required":["target","delta"]},
                    "wait":{"type":"object","properties":{"ms":{"type":"integer","minimum":0}},"required":["ms"]}
                }}
            }}),
            &["steps"],
        ),
        function("clear", &drawing("Clear the annotations."), json!({}), &[]),
        function(
            "semantic_action",
            "Request a native action such as focus_window, launch_app, open_url or clipboard_paste. Use click or key to minimize or close a window.",
            json!({
                "intent":string,
                "target":{"type":"string","description":"Plain text such as a window title, application name, URL or paste content."},
                "expected_effect":{"type":"string","description":"Describe the expected change for verification."}
            }),
            &["intent", "target", "expected_effect"],
        ),
    ]
}

pub(in crate::models) fn allow_finish_on_success(tools: &mut [Value]) {
    for tool in tools {
        if FinishOnSuccess::for_tool(tool["name"].as_str().unwrap_or_default())
            != FinishOnSuccess::Never
        {
            tool["parameters"]["properties"]["finish_on_success"] = json!({
                "type":"boolean",
                "description":"Set true when this single action completes the user's request and no further step or written answer is needed."
            });
        }
    }
}

// Gemini's Schema protobuf rejects additionalProperties.
pub(in crate::models) fn strip_additional_properties(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("additionalProperties");
            for child in map.values_mut() {
                strip_additional_properties(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_additional_properties(item);
            }
        }
        _ => {}
    }
}

const TARGET_ERROR: &str = r#"TARGET_MODE_MISMATCH: Use query only, e.g. {"query":"Save"}, for each target or drag endpoint. Omit coordinates."#;

const BOX_FORM: &str = r#"Fractions of the screenshot, like click points: x and y are the top left corner, width and height the size, each from 0 to 1 and never pixels. Example: {"x":0.1,"y":0.2,"width":0.3,"height":0.05}."#;

const RADIUS_FORM: &str = "Radius as a fraction of the screenshot width, above 0 and at most 1: 0.05 is 5% of the width. Never pixels.";

const NO_FRAME: &str = "No screenshot to draw on yet. Wait for the next screenshot, then draw.";

const TARGET_MODE_MISMATCH: &str = "TARGET_MODE_MISMATCH";

pub(in crate::models) struct ToolError {
    pub error: ModelError,
    code: &'static str,
}

impl ToolError {
    pub(in crate::models) fn is_target_mismatch(&self) -> bool {
        self.code == TARGET_MODE_MISMATCH
    }
}

impl From<ModelError> for ToolError {
    fn from(error: ModelError) -> Self {
        Self {
            error,
            code: "INVALID_TOOL_ARGUMENTS",
        }
    }
}

pub(in crate::models) fn feedback<T>(result: &Result<T, ToolError>) -> Value {
    match result {
        Err(failure) => {
            json!({"status":"failed","code":failure.code,"error":failure.error.to_string()})
        }
        Ok(_) => {
            json!({"status":"skipped","error":"Skipped due to another invalid call. Retry the corrected batch."})
        }
    }
}

pub(in crate::models) struct RejectedBatch {
    pub error: ModelError,
    pub responses: Vec<Value>,
}

/// Stage all calls in provider order. Even skipped siblings need a tool result.
pub(in crate::models) fn batch<'a>(
    motor: super::MotorMode,
    calls: impl Iterator<Item = &'a super::chat::Call>,
    chat: bool,
    frame: Option<Rect>,
) -> Result<(Vec<Update>, FinishOnSuccess), RejectedBatch> {
    let results: Vec<_> = calls
        .map(|call| checked(motor, &call.name, call.args()?, chat, frame))
        .collect();
    let mut finish = FinishOnSuccess::Never;
    let mut updates = Vec::with_capacity(results.len());
    if let Some(index) = results.iter().position(Result::is_err) {
        let responses = results.iter().map(feedback).collect();
        let mut results = results;
        let failure = results.swap_remove(index).unwrap_err();
        return Err(RejectedBatch {
            error: failure.error,
            responses,
        });
    }
    if let [Ok((_, rule))] = results.as_slice() {
        finish = *rule;
    }
    updates.extend(results.into_iter().flatten().map(|(update, _)| update));
    Ok((updates, finish))
}

fn serialized_coordinates(text: &str) -> bool {
    serde_json::from_str::<Value>(text.trim()).is_ok_and(|v| {
        v.as_object().is_some_and(|o| {
            o.contains_key("bounds")
                || o.contains_key("point")
                || o.contains_key("x")
                || o.contains_key("y")
        })
    })
}

fn valid_query_str(text: &str) -> bool {
    let trimmed = text.trim();
    let query = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("query:"))
        .map_or(trimmed, |prefix| {
            let _ = prefix;
            trimmed[6..].trim()
        });
    !query.is_empty() && !serialized_coordinates(query) && !coordinate_pair(query)
}

fn query_only(value: &Value) -> bool {
    value.as_str().is_some_and(valid_query_str)
        || (value.as_object().is_some_and(|o| o.len() == 1)
            && value["query"].as_str().is_some_and(valid_query_str))
}

fn check_block_mode(motor: super::MotorMode, steps: &Value) -> Result<(), ToolError> {
    let Some(steps) = steps.as_array() else {
        return Ok(());
    };
    for step in steps {
        for name in ["move", "click", "scroll"] {
            if let Some(args) = step.get(name) {
                check_mode(motor, name, args)?;
            }
        }
    }
    Ok(())
}

impl ActionBlock {
    /// Experimental opt-in decoder. Never run this on streamed text fragments.
    /// Each argument is a JSON string. Separate complete steps with semicolons.
    pub fn parse_terse(line: &str, motor: super::MotorMode) -> Result<Self, ModelError> {
        let syntax = || invalid("Expected a complete click, type or key proposal");
        if line.contains(['\r', '\n']) {
            return Err(syntax());
        }
        let mut rest = line.trim();
        let mut steps = Vec::new();
        loop {
            if steps.len() == Self::MAX_STEPS {
                return Err(invalid("Expected 1 to 3 steps"));
            }
            let (verb, arg) = rest.split_once(' ').ok_or_else(syntax)?;
            let (field, raw) = arg.trim_start().split_once('=').ok_or_else(syntax)?;
            let grounded = verb == "click" && motor == super::MotorMode::Grounded;
            if grounded
                && (matches!(field, "x" | "y" | "point" | "bounds")
                    || raw.starts_with(['{', '['])
                    || coordinate_pair(raw))
            {
                return Err(invalid(TARGET_ERROR));
            }
            let mut values = serde_json::Deserializer::from_str(raw).into_iter::<String>();
            let value = values.next().and_then(Result::ok).ok_or_else(syntax)?;
            let step = match (verb, field) {
                ("click", "target") => {
                    json!({"click":{"target":{"query":value},"button":"left","count":1}})
                }
                ("type", "text") => json!({"type_text":{"text":value}}),
                ("key", "name") => {
                    json!({"press_key":{"chord":value.split('+').map(str::trim).collect::<Vec<_>>()}})
                }
                _ => return Err(syntax()),
            };
            steps.push(step);
            rest = raw[values.byte_offset()..].trim_start();
            if rest.is_empty() {
                break;
            }
            rest = rest.strip_prefix(';').ok_or_else(syntax)?.trim_start();
        }
        let (Update::Block(block), _) =
            checked(motor, "action_block", json!({"steps":steps}), false, None)
                .map_err(|failure| failure.error)?
        else {
            unreachable!()
        };
        Ok(block)
    }
}

fn coordinate_pair(query: &str) -> bool {
    let mut parts = query
        .trim_matches([' ', '(', ')', '[', ']'])
        .split([',', ' '])
        .filter(|v| !v.is_empty());
    (0..2).all(|_| parts.next().is_some_and(|v| v.parse::<f64>().is_ok())) && parts.next().is_none()
}

fn check_mode(motor: super::MotorMode, name: &str, args: &Value) -> Result<(), ToolError> {
    if motor == super::MotorMode::Grounded {
        let valid = match name {
            "action_block" => {
                check_block_mode(motor, &args["steps"])?;
                true
            }
            "semantic_action" => !args["target"].as_str().is_some_and(serialized_coordinates),
            "drag" => {
                query_only(&args["from"])
                    && query_only(&args["to"])
                    && args.get("point").is_none()
                    && args.get("bounds").is_none()
                    && args.get("target").is_none()
            }
            "click" | "move" | "scroll" | "inspect" => {
                (name == "inspect" && args.is_object() && args["target"].is_null()
                    || query_only(&args["target"]))
                    && ["point", "bounds", "from", "to"]
                        .iter()
                        .all(|key| args.get(key).is_none())
            }
            _ => true,
        };
        if !valid {
            return Err(ToolError {
                error: invalid(TARGET_ERROR),
                code: TARGET_MODE_MISMATCH,
            });
        }
    }
    Ok(())
}

fn check_fields(name: &str, args: &Value, chat: bool) -> Result<(), ModelError> {
    // Top-level keys do not vary with motor mode.
    static SCHEMAS: LazyLock<Vec<Value>> =
        LazyLock::new(|| declarations(super::MotorMode::Unspecified));
    let schema = SCHEMAS
        .iter()
        .find(|tool| tool["name"] == name)
        .ok_or_else(|| invalid("Unknown desktop tool"))?;
    if args.as_object().is_some_and(|args| {
        args.keys().any(|key| {
            !(chat && key == "finish_on_success")
                && schema["parameters"]["properties"].get(key).is_none()
        })
    }) {
        return Err(invalid(
            "Unexpected tool argument. Use only declared fields.",
        ));
    }
    Ok(())
}

/// A typed gateway action is externally tagged. Check the original fields
/// before serde can discard an extra coordinate next to a valid target.
pub(in crate::models) fn gateway_update(
    motor: super::MotorMode,
    value: Value,
) -> Result<Update, ToolError> {
    if let Some(steps) = value.get("block") {
        check_block_mode(motor, steps)?;
    }
    if let Some(args) = value.get("semantic_action") {
        check_mode(motor, "semantic_action", args)?;
    }
    if let Some(action) = value["ready"].as_object() {
        for (name, args) in action {
            check_mode(motor, name, args)?;
            // Typed text and wait carry a string and a Duration, respectively.
            if !matches!(name.as_str(), "text" | "wait") {
                check_fields(name, args, false)?;
            }
        }
    }
    validated(serde_json::from_value(value).map_err(|_| super::transport::invalid_response())?)
        .map_err(Into::into)
}

/// Check the raw object before the permissive legacy target parser can discard fields.
///
/// `frame` is the desktop rectangle of the screenshot the model saw, the one
/// its envelope names. Drawing geometry arrives as fractions of that
/// screenshot, like points, and leaves as the desktop pixels the canvas uses.
pub(in crate::models) fn checked(
    motor: super::MotorMode,
    name: &str,
    args: Value,
    chat: bool,
    frame: Option<Rect>,
) -> Result<(Update, FinishOnSuccess), ToolError> {
    let validate = || -> Result<_, ToolError> {
        check_mode(motor, name, &args)?;
        let finish = match args.get("finish_on_success") {
            None | Some(Value::Null | Value::Bool(false)) => FinishOnSuccess::Never,
            Some(Value::Bool(true)) => FinishOnSuccess::for_tool(name),
            Some(_) => return Err(invalid("finish_on_success must be a boolean").into()),
        };
        let update = parse(name, &args, frame).and_then(validated)?;
        check_fields(name, &args, chat)?;
        Ok((update, finish))
    };
    validate().inspect_err(|failure| warn_rejected(name, &args, &failure.error))
}

// Only declared field names and numbers in numeric fields are safe to show.
// The schema also bounds recursion and output size regardless of the payload.
fn sanitized(args: &Value, schema: &Value) -> Value {
    match args {
        Value::Object(fields) => {
            let mut summary = serde_json::Map::new();
            if let Some(properties) = schema["properties"].as_object() {
                for (key, property) in properties {
                    if let Some(value) = fields.get(key) {
                        summary.insert(key.clone(), sanitized(value, property));
                    }
                }
            }
            if fields.len() > summary.len() {
                summary.insert("extra_fields".into(), json!(fields.len() - summary.len()));
            }
            Value::Object(summary)
        }
        Value::Number(_) if matches!(schema["type"].as_str(), Some("number" | "integer")) => {
            args.clone()
        }
        Value::Number(_) => json!("<number>"),
        Value::String(_) => json!("<string>"),
        Value::Array(items) => json!({"items":items.len()}),
        Value::Bool(_) | Value::Null => args.clone(),
    }
}

pub(in crate::models) fn warn_rejected(name: &str, args: &Value, error: &ModelError) {
    let tool = declarations(super::MotorMode::Unspecified)
        .into_iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_default();
    tracing::warn!(
        tool = tool["name"].as_str().unwrap_or("<unknown>"),
        reason = %error,
        args = %sanitized(args, &tool["parameters"]),
        "Rejected desktop tool call"
    );
}

#[cfg(test)]
pub(in crate::models) fn update(name: &str, args: Value) -> Result<Update, ModelError> {
    checked(
        super::MotorMode::Unspecified,
        name,
        args,
        false,
        Some(tests::FRAME),
    )
    .map(|(update, _)| update)
    .map_err(|failure| failure.error)
}

fn invalid(message: impl Into<String>) -> ModelError {
    ModelError::Protocol(message.into())
}

// Live can encode an integer as 1.0. Never round fractional values or
// saturate a conversion. Keep native JSON integers at their full precision.
fn integer<T: TryFrom<i128>>(value: &Value, expected: &str) -> Result<T, ModelError> {
    value
        .as_number()
        .and_then(|n| {
            n.as_i128().or_else(|| {
                let f = n.as_f64()?;
                (f.fract() == 0.0 && f.abs() < (1u64 << 53) as f64).then_some(f as i128)
            })
        })
        .and_then(|n| T::try_from(n).ok())
        .ok_or_else(|| invalid(expected))
}

fn point(value: &Value, field: &str) -> Result<NormPoint, ModelError> {
    let axis = |key: &str| {
        value[key]
            .as_f64()
            .ok_or_else(|| invalid(format!("{field}.{key} must be a number in [0,1]")))
    };
    Ok(NormPoint {
        x: axis("x")?,
        y: axis("y")?,
    })
}

fn fraction(value: &Value, field: &str, extent: &str) -> Result<f64, ModelError> {
    match value.as_f64() {
        Some(v) if (0.0..=1.0).contains(&v) => Ok(v),
        got => Err(invalid(format!(
            "{field} must be a fraction of the screenshot {extent} from 0 to 1{}. {BOX_FORM}",
            got.map(|v| format!(", not {v}")).unwrap_or_default()
        ))),
    }
}

/// A box in screenshot fractions, as desktop pixels of `frame`.
fn rect(value: &Value, field: &str, frame: Option<Rect>) -> Result<Rect, ModelError> {
    let x = fraction(&value["x"], &format!("{field}.x"), "width")?;
    let y = fraction(&value["y"], &format!("{field}.y"), "height")?;
    let width = fraction(&value["width"], &format!("{field}.width"), "width")?;
    let height = fraction(&value["height"], &format!("{field}.height"), "height")?;
    if width == 0.0 || height == 0.0 {
        return Err(invalid(format!(
            "{field}.width and {field}.height must be greater than 0. {BOX_FORM}"
        )));
    }
    let frame = frame.ok_or_else(|| invalid(NO_FRAME))?;
    let (x, width) = span(frame.x, frame.width, x, width);
    let (y, height) = span(frame.y, frame.height, y, height);
    Ok(Rect {
        x,
        y,
        width,
        height,
    })
}

/// One axis of a box. A box that runs past the far edge stops at that edge.
fn span(start: i32, size: u32, from: f64, length: f64) -> (i32, u32) {
    let pixel = |v: f64| (v.min(1.0) * f64::from(size)).round() as u32;
    let first = pixel(from).min(size.saturating_sub(1));
    let end = pixel(from + length).clamp(first + 1, size.max(first + 1));
    (start.saturating_add_unsigned(first), end - first)
}

/// A radius as a fraction of the screenshot width, in desktop pixels of `frame`.
fn radius(value: &Value, field: &str, frame: Option<Rect>) -> Result<f64, ModelError> {
    let radius = value
        .as_f64()
        .filter(|r| *r > 0.0 && *r <= 1.0)
        .ok_or_else(|| {
            let got = value.as_f64().map(|v| format!(", not {v}"));
            invalid(format!(
                "{field} must be a fraction of the screenshot width above 0 and at most 1{}. {RADIUS_FORM}",
                got.unwrap_or_default()
            ))
        })?;
    let frame = frame.ok_or_else(|| invalid(NO_FRAME))?;
    Ok(radius * f64::from(frame.width))
}

fn overlay_shape(
    value: &Value,
    index: usize,
    frame: Option<Rect>,
) -> Result<OverlayShape, ModelError> {
    let prefix = format!("shapes[{index}]");
    let Some(entries) = value.as_object().filter(|entries| entries.len() == 1) else {
        return Err(invalid(format!(
            "{prefix} must be an object specifying exactly one of circle, box, arrow or label"
        )));
    };
    let (kind, body) = entries.iter().next().expect("checked len == 1");
    let kind = match kind.as_str() {
        "circle" | "box" | "arrow" | "label" => kind.as_str(),
        _ => {
            return Err(invalid(format!(
                "{prefix} must specify one of circle, box, arrow or label"
            )));
        }
    };
    if !body.is_object() {
        return Err(invalid(format!("{prefix}.{kind} must be a JSON object")));
    }
    match kind {
        "circle" => Ok(OverlayShape::Circle {
            center: point(&body["center"], &format!("{prefix}.circle.center"))?,
            radius_px: radius(&body["radius"], &format!("{prefix}.circle.radius"), frame)?,
        }),
        "box" => Ok(OverlayShape::Box {
            bounds: rect(&body["bounds"], &format!("{prefix}.box.bounds"), frame)?,
        }),
        "arrow" => Ok(OverlayShape::Arrow {
            from: point(&body["from"], &format!("{prefix}.arrow.from"))?,
            to: point(&body["to"], &format!("{prefix}.arrow.to"))?,
        }),
        "label" => Ok(OverlayShape::Label {
            at: point(&body["at"], &format!("{prefix}.label.at"))?,
            text: body["text"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| invalid(format!("{prefix}.label.text must be a string")))?,
        }),
        _ => Err(invalid(format!(
            "{prefix} must specify one of circle, box, arrow or label"
        ))),
    }
}

fn target(value: &Value, field: &str) -> Result<Target, ModelError> {
    if let Some(query) = value.as_str() {
        let trimmed = query.trim();
        let stripped = trimmed
            .get(..6)
            .filter(|prefix| prefix.eq_ignore_ascii_case("query:"))
            .map(|_| trimmed[6..].trim())
            .filter(|rest| !rest.is_empty());
        return Ok(Target::Query(stripped.unwrap_or(query).into()));
    }
    if let Some(fields) = value.as_object().filter(|fields| fields.len() == 1) {
        if let Some(query) = fields.get("query").and_then(Value::as_str) {
            return Ok(Target::Query(query.into()));
        }
        if let Some(p) = fields.get("point") {
            return point(p, &format!("{field}.point")).map(Target::Point);
        }
    }
    Err(invalid(format!(
        r#"{field} must contain exactly one of {{"query":"label"}} or {{"point":{{"x":0.5,"y":0.5}}}} with coordinates in [0,1]"#
    )))
}

fn parse(name: &str, args: &Value, frame: Option<Rect>) -> Result<Update, ModelError> {
    if !args.is_object() {
        return Err(invalid("Tool arguments must be a JSON object"));
    }
    let string = |key: &str| {
        args[key]
            .as_str()
            .map(String::from)
            .ok_or_else(|| invalid(format!("{key} must be a string")))
    };
    let action = match name {
        "action_block" => {
            let mut steps = args["steps"].clone();
            if let Some(items) = steps.as_array_mut() {
                for item in items {
                    let Some(map) = item.as_object_mut() else {
                        continue;
                    };
                    for variant in ["move", "click", "scroll"] {
                        if let Some(body) = map.get_mut(variant).and_then(Value::as_object_mut)
                            && let Some(raw) = body.get("target")
                            && raw.is_string()
                            && let Ok(Target::Query(q)) = target(raw, "target")
                        {
                            body.insert("target".into(), json!({"query": q}));
                        }
                    }
                }
            }
            return serde_json::from_value(steps)
                .map(Update::Block)
                .map_err(|_| invalid("Expected 1 to 3 complete action steps"));
        }
        "annotate" => {
            let shapes = match args.get("shapes") {
                Some(Value::Array(shapes)) if !shapes.is_empty() && shapes.len() <= 16 => shapes,
                _ => {
                    return Err(invalid(
                        "shapes must contain a non-empty array of 1 to 16 overlay shapes",
                    ));
                }
            };
            let changes = shapes
                .iter()
                .enumerate()
                .map(|(i, shape)| overlay_shape(shape, i, frame))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Update::SceneDelta {
                base_revision: 0,
                changes,
            });
        }
        "semantic_action" => {
            return Ok(Update::SemanticAction {
                intent: string("intent")?,
                target: string("target")?,
                expected_effect: string("expected_effect")?,
            });
        }
        "text" => Action::Text(string("text")?),
        "wait" => Action::Wait(Duration::from_millis(integer(
            &args["ms"],
            "ms must be a nonnegative integer in milliseconds",
        )?)),
        "stop" => Action::Stop,
        "clear" => Action::Clear,
        "move" => Action::Move {
            target: target(&args["target"], "target")?,
        },
        "click" => Action::Click {
            target: target(&args["target"], "target")?,
            button: match args.get("button") {
                None | Some(Value::Null) => MouseButton::Left,
                Some(value) => match value.as_str() {
                    Some("left") => MouseButton::Left,
                    Some("middle") => MouseButton::Middle,
                    Some("right") => MouseButton::Right,
                    _ => return Err(invalid("button must be left, middle or right")),
                },
            },
            count: match args.get("count") {
                None | Some(Value::Null) => 1,
                Some(n) => integer(n, "count must be an integer in [1,255]")?,
            },
        },
        "drag" => Action::Drag {
            from: target(&args["from"], "from")?,
            to: target(&args["to"], "to")?,
        },
        "scroll" => Action::Scroll {
            target: target(&args["target"], "target")?,
            delta: integer(&args["delta"], "delta must be a signed 32-bit integer")?,
        },
        "key" => Action::Key {
            chord: Vec::<String>::deserialize(&args["chord"]).map_err(|_| {
                invalid(r#"chord must be an array of key names, e.g. ["Ctrl","L"]"#)
            })?,
        },
        "inspect" => Action::Inspect {
            target: args
                .get("target")
                .filter(|v| !v.is_null())
                .map(|v| target(v, "target"))
                .transpose()?,
        },
        "circle" => Action::Circle {
            center: point(&args["center"], "center")?,
            radius_px: radius(&args["radius"], "radius", frame)?,
        },
        "box" => Action::Box {
            bounds: rect(&args["bounds"], "bounds", frame)?,
        },
        "arrow" => Action::Arrow {
            from: point(&args["from"], "from")?,
            to: point(&args["to"], "to")?,
        },
        "label" => Action::Label {
            at: point(&args["at"], "at")?,
            text: string("text")?,
        },
        _ => {
            return Err(invalid(
                "Unknown desktop tool. Use a declared function name.",
            ));
        }
    };
    Ok(Update::Ready(action))
}

pub fn valid_point(p: NormPoint) -> bool {
    (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)
}

fn validated(update: Update) -> Result<Update, ModelError> {
    ControlValidation::update(&update).map_err(|error| match error {
        ControlError::InvalidRequest(reason) => invalid(reason),
        other => invalid(other.to_string()),
    })?;
    Ok(update)
}

#[derive(Default, Clone, Copy)]
pub(in crate::models) struct Scene {
    pub observation_id: Option<u64>,
    pub revision: u64,
    /// Desktop bounds of that observation: what drawing fractions refer to.
    pub frame: Option<Rect>,
}

impl Scene {
    pub fn event(
        self,
        ctx: &Ctx,
        seq: &mut u64,
        command_id: String,
        mut update: Update,
    ) -> BrainEvent {
        *seq += 1;
        if let Update::SceneDelta { base_revision, .. } = &mut update {
            *base_revision = self.revision;
        }
        BrainEvent::Update {
            envelope: Envelope {
                session_id: ctx.session_id.clone(),
                generation_id: ctx.generation_id,
                seq: *seq,
                command_id,
                observation_id: self.observation_id,
                scene_revision: self.revision,
            },
            update,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_schema_and_gateway_enforce_the_same_grounded_targets() {
        let mode = super::super::MotorMode::Grounded;
        let steps = json!([{"wait":{"ms":1}},{"move":{"target":{"point":{"x":0.2,"y":0.4}}}}]);
        let args = json!({"steps":steps});
        assert!(
            checked(mode, "action_block", args.clone(), false, None)
                .unwrap_err()
                .is_target_mismatch()
        );
        assert!(
            gateway_update(mode, json!({"block":steps}))
                .unwrap_err()
                .is_target_mismatch()
        );
        assert!(matches!(update("action_block", args), Ok(Update::Block(_))));
        assert!(update("action_block", json!({"steps":steps,"extra":1})).is_err());
        assert!(
            update(
                "action_block",
                json!({"steps":[{"wait":{"ms":1,"extra":1}}]})
            )
            .is_err()
        );
    }

    /// A 1x monitor left of and above the desktop origin.
    pub(super) const FRAME: Rect = Rect {
        x: -1920,
        y: -200,
        width: 1920,
        height: 1080,
    };

    fn drawn(name: &str, args: Value, frame: Rect) -> Result<Update, ModelError> {
        checked(
            super::super::MotorMode::Unspecified,
            name,
            args,
            false,
            Some(frame),
        )
        .map(|(update, _)| update)
        .map_err(|failure| failure.error)
    }

    fn boxed(frame: Rect, bounds: Value) -> Rect {
        match drawn("box", json!({ "bounds": bounds }), frame).unwrap() {
            Update::Ready(Action::Box { bounds }) => bounds,
            other => panic!("{other:?}"),
        }
    }

    fn radius_px(frame: Rect, radius: f64) -> f64 {
        let args = json!({"center":{"x":0.5,"y":0.5},"radius":radius});
        match drawn("circle", args, frame).unwrap() {
            Update::Ready(Action::Circle { radius_px, .. }) => radius_px,
            other => panic!("{other:?}"),
        }
    }

    const RETINA: Rect = Rect {
        x: 0,
        y: 0,
        width: 3600,
        height: 2338,
    };
    const HD: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    #[test]
    fn a_box_in_screenshot_fractions_lands_on_the_desktop_pixels_of_that_screenshot() {
        let quarter = json!({"x":0.25,"y":0.1,"width":0.1,"height":0.05});
        // A 2x Retina screen: the fractions scale with its 3600 backing pixels.
        assert_eq!(
            boxed(RETINA, quarter.clone()),
            Rect {
                x: 900,
                y: 234,
                width: 360,
                height: 117,
            }
        );
        assert_eq!(
            boxed(HD, quarter.clone()),
            Rect {
                x: 480,
                y: 108,
                width: 192,
                height: 54,
            }
        );
        // A monitor away from the desktop origin keeps its own offset.
        assert_eq!(
            boxed(FRAME, quarter),
            Rect {
                x: -1920 + 480,
                y: -200 + 108,
                width: 192,
                height: 54,
            }
        );
        let right_of_retina = Rect {
            x: 3600,
            y: 300,
            ..HD
        };
        assert_eq!(
            boxed(right_of_retina, json!({"x":0,"y":0,"width":1,"height":1})),
            right_of_retina
        );
        // The reported session: Claude saw the 3600x2338 screen as 1568x1018
        // and framed the logo at 4,104 60x50 of that image.
        let (w, h) = (1568., 1018.);
        assert_eq!(
            boxed(
                RETINA,
                json!({"x":4./w,"y":104./h,"width":60./w,"height":50./h})
            ),
            Rect {
                x: 9,
                y: 239,
                width: 138,
                height: 115,
            }
        );
        // A box that runs past an edge stops there and keeps at least a pixel.
        assert_eq!(
            boxed(HD, json!({"x":0.9,"y":1,"width":0.5,"height":0.25})),
            Rect {
                x: 1728,
                y: 1079,
                width: 192,
                height: 1,
            }
        );
    }

    #[test]
    fn a_circle_radius_is_the_same_fraction_of_the_screen_at_any_scale() {
        assert_eq!(radius_px(RETINA, 0.05), 180.);
        assert_eq!(radius_px(HD, 0.05), 96.);
        assert_eq!(radius_px(FRAME, 0.05), 96.);
        // 2x has twice the pixels per point, so this is about the same size to the eye.
        let points = |frame: Rect, scale: f64| radius_px(frame, 0.05) / scale;
        assert!((points(RETINA, 2.) - points(HD, 1.)).abs() < 0.1 * points(HD, 1.));
        let args = json!({"shapes":[{"circle":{"center":{"x":0.5,"y":0.5},"radius":0.25}}]});
        assert!(matches!(
            drawn("annotate", args, RETINA).unwrap(),
            Update::SceneDelta { changes, .. }
                if changes == [OverlayShape::Circle {
                    center: NormPoint { x: 0.5, y: 0.5 },
                    radius_px: 900.,
                }]
        ));
    }

    #[test]
    fn pixel_sized_drawings_are_rejected_with_the_fraction_form() {
        let pixels = json!({"x":4,"y":104,"width":60,"height":50});
        let err = drawn("box", json!({ "bounds": pixels }), RETINA)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("bounds.x must be a fraction of the screenshot width from 0 to 1, not 4")
                && err.contains(r#"{"x":0.1,"y":0.2,"width":0.3,"height":0.05}"#)
                && err.contains("never pixels"),
            "{err}"
        );
        let err = drawn(
            "circle",
            json!({"center":{"x":0.5,"y":0.5},"radius":200}),
            RETINA,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(
                "radius must be a fraction of the screenshot width above 0 and at most 1, not 200"
            ) && err.contains("Never pixels"),
            "{err}"
        );
        let legacy = json!({"center":{"x":0.5,"y":0.5},"radius_px":12});
        let err = drawn("circle", legacy, RETINA).unwrap_err().to_string();
        assert!(err.contains("radius must be a fraction"), "{err}");
        for bad in [
            json!({"x":-0.1,"y":0,"width":0.1,"height":0.1}),
            json!({"x":0,"y":0,"width":0,"height":0.1}),
            json!({"x":0,"y":0,"width":0.1}),
            json!({"x":"0.1","y":0,"width":0.1,"height":0.1}),
        ] {
            let err = drawn("box", json!({ "bounds": bad }), RETINA).unwrap_err();
            assert!(err.to_string().contains(BOX_FORM), "{err}");
        }
        for radius in [json!(0), json!(-0.1), json!(1.5), json!(null)] {
            let args = json!({"center":{"x":0.5,"y":0.5},"radius":radius});
            assert!(drawn("circle", args, RETINA).is_err());
        }
        // Without a screenshot there is nothing to measure against.
        let err = checked(
            super::super::MotorMode::Unspecified,
            "box",
            json!({"bounds":{"x":0,"y":0,"width":0.5,"height":0.5}}),
            false,
            None,
        )
        .unwrap_err();
        assert!(err.error.to_string().contains(NO_FRAME), "{}", err.error);
    }

    #[test]
    fn drawing_schemas_describe_fractions_and_no_pixels() {
        let tools = declarations(super::super::MotorMode::Direct);
        let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap().clone();
        let bounds = &tool("box")["parameters"]["properties"]["bounds"];
        for axis in ["x", "y", "width", "height"] {
            assert_eq!(bounds["properties"][axis]["type"], "number");
            assert_eq!(bounds["properties"][axis]["maximum"], 1);
        }
        assert_eq!(bounds["description"], BOX_FORM);
        let circle = &tool("circle")["parameters"];
        assert_eq!(circle["required"], json!(["center", "radius"]));
        assert_eq!(circle["properties"]["radius"]["maximum"], 1);
        let annotate = tool("annotate");
        let item = &annotate["parameters"]["properties"]["shapes"]["items"]["properties"];
        assert_eq!(item["circle"]["required"], json!(["center", "radius"]));
        assert_eq!(item["box"]["properties"]["bounds"], *bounds);
        for name in ["circle", "box", "annotate"] {
            let text = tool(name).to_string();
            assert!(
                !text.contains("radius_px") && !text.contains("desktop pixels"),
                "{name}"
            );
        }
    }

    #[test]
    fn annotate_requires_one_to_sixteen_shapes() {
        let shape = json!({"circle":{"center":{"x":0.5,"y":0.5},"radius":0.05}});
        for count in [0, 16, 17] {
            let args = json!({"shapes":vec![shape.clone(); count]});
            assert_eq!(update("annotate", args).is_ok(), count == 16, "{count}");
        }
        assert!(update("annotate", json!({})).is_err());
        assert!(update("annotate", json!({"shapes":shape})).is_err());
    }

    #[test]
    fn annotate_reuses_strict_field_parsers_and_reports_indexed_paths() {
        assert_eq!(
            update(
                "annotate",
                json!({"shapes":[
                    {"box":{"bounds":{"x":0.5,"y":0,"width":0.25,"height":1.0}}}
                ]})
            )
            .unwrap(),
            Update::SceneDelta {
                base_revision: 0,
                changes: vec![OverlayShape::Box {
                    bounds: Rect {
                        x: -960,
                        y: -200,
                        width: 480,
                        height: 1080,
                    },
                }],
            }
        );

        let err = update(
            "annotate",
            json!({"shapes":[{"circle":{"center":[0.5, 0.5],"radius":0.1}}]}),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("shapes[0].circle.center.x"),
            "{err}"
        );

        let err = update(
            "annotate",
            json!({"shapes":[
                {"label":{"at":{"x":0.1,"y":0.2},"text":"ok"}},
                {"circle":{"center":{"x":0.5,"y":0.5},"radius":null}}
            ]}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("shapes[1].circle.radius"), "{err}");

        let err = update(
            "annotate",
            json!({"shapes":[
                {"label":{"at":{"x":0.1,"y":0.2},"text":"ok"}},
                {"box":{"bounds":{"x":12,"y":0,"width":0.1,"height":0.1}}}
            ]}),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("shapes[1].box.bounds.x must be a fraction"),
            "{err}"
        );

        let err = update(
            "annotate",
            json!({"shapes":[
                {"circle":{"center":{"x":0.5,"y":0.5},"radius":0.1},"clear":{}}
            ]}),
        )
        .unwrap_err();
        assert!(err.to_string().contains("shapes[0]"), "{err}");

        let err = update("annotate", json!({"shapes":["bad"]})).unwrap_err();
        assert!(err.to_string().contains("shapes[0]"), "{err}");

        let err = update("annotate", json!({"shapes":[{"PRIVATE":null}]})).unwrap_err();
        assert!(
            err.to_string().contains("shapes[0]") && !err.to_string().contains("PRIVATE"),
            "{err}"
        );
    }

    #[test]
    fn grounded_mode_accepts_plain_string_labels_and_defaulted_action_block_clicks() {
        for (name, args) in [
            ("click", json!({"target":"COUNT"})),
            ("move", json!({"target":"query: NEXT"})),
            ("scroll", json!({"target":"List","delta":-3})),
            ("drag", json!({"from":"File","to":"Bin"})),
            (
                "action_block",
                json!({"steps":[
                    {"click":{"target":"COUNT"}},
                    {"click":{"target":{"query":"NEXT"}}},
                    {"type_text":{"text":"ok"}}
                ]}),
            ),
        ] {
            let parsed = checked(super::super::MotorMode::Grounded, name, args, true, None)
                .unwrap_or_else(|e| panic!("{name} failed: {}", e.error));
            if name == "action_block"
                && let (Update::Block(block), _) = parsed
            {
                assert_eq!(block.steps().len(), 3);
                assert!(matches!(
                    &block.steps()[0],
                    crate::control::ActionBlockStep::Click {
                        target: Target::Query(q),
                        button: MouseButton::Left,
                        count: 1,
                    } if q == "COUNT"
                ));
            }
        }

        for bad in [
            json!({"target":""}),
            json!({"target":"0.3,0.4"}),
            json!({"target":"query: 0.3,0.4"}),
            json!({"target":"{\"point\":{\"x\":0,\"y\":1}}"}),
            json!({"target":{"query":"Save","point":{"x":0,"y":1}}}),
        ] {
            let err = checked(super::super::MotorMode::Grounded, "click", bad, true, None)
                .expect_err("coordinates must fail TARGET_MODE_MISMATCH");
            assert!(err.is_target_mismatch(), "{}", err.error);
        }

        assert!(
            checked(
                super::super::MotorMode::Grounded,
                "action_block",
                json!({"steps":[{"click":{"target":"0.2,0.5"}}]}),
                true,
                None,
            )
            .is_err()
        );
        assert!(
            checked(
                super::super::MotorMode::Grounded,
                "action_block",
                json!({"steps":[
                    {"type_text":{"text":"1"}},
                    {"type_text":{"text":"2"}},
                    {"type_text":{"text":"3"}},
                    {"type_text":{"text":"4"}}
                ]}),
                true,
                None,
            )
            .is_err()
        );
    }
}
