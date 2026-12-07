//! B3: `build_node_from_spec` and parent-snapshot helpers.
//!
//! Faithful port of `buildNodeFromSpec`
//! (`apps/web/src/services/ai/design-validation-fixes.ts:307-372`)
//! and the tiny snapshot helpers used by the `addChild` branch of
//! `apply_validation_fixes`.
//!
//! Named paths use host-provided icon geometry when available. Missing names
//! or lookup misses still produce a placeholder path.

use jian_ops_schema::node::path::PathNode;
use jian_ops_schema::node::PenNode;
use jian_ops_schema::node::{ContainerProps, FrameNode, RectangleNode};
use jian_ops_schema::node::{CornerRadius, FontWeight, PenNodeBase, TextContent, TextNode};
use jian_ops_schema::sizing::SizingBehavior;
use jian_ops_schema::style::{PenFill, PenStroke, SolidFillBody, StrokeThickness};
use serde_json::Value;

use crate::types::{IconResolver, ResolvedIconStyle};

// NOTE: `is_valid_hex_color` is private in `validation_fixes.rs` —
// we duplicate the tiny predicate here to avoid a visibility change.
fn is_valid_hex_color(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('#') else {
        return false;
    };
    let len = rest.len();
    if len != 3 && len != 4 && len != 6 && len != 8 {
        return false;
    }
    rest.chars().all(|c| c.is_ascii_hexdigit())
}

// ── Sizing from JSON value ─────────────────────────────────────────────────────

/// Parse a `width` / `height` spec field into a `SizingBehavior`.
/// Accepts numbers and keyword strings (`"fill_container"` / `"fit_content"`).
fn parse_sizing(v: &Value) -> Option<SizingBehavior> {
    if let Some(n) = v.as_f64() {
        return Some(SizingBehavior::Number(n));
    }
    if let Some(s) = v.as_str() {
        use jian_ops_schema::sizing::SizingKeyword;
        match s {
            "fill_container" => return Some(SizingBehavior::Keyword(SizingKeyword::FillContainer)),
            "fit_content" => return Some(SizingBehavior::Keyword(SizingKeyword::FitContent)),
            _ => {}
        }
    }
    None
}

// ── Fill from hex string ───────────────────────────────────────────────────────

fn solid_fill_from_hex(hex: &str) -> Vec<PenFill> {
    vec![PenFill::Solid(SolidFillBody {
        color: hex.to_string(),
        explain: None,
        opacity: None,
        blend_mode: None,
    })]
}

// ── Interactivity from JSON spec ────────────────────────────────────────────────

/// Parse the optional `events` / `bindings` / `state` blocks off the raw
/// vision-LLM spec so the rebuilt node stays functional. Each field
/// deserializes independently; a malformed block is dropped (`None`)
/// rather than failing the whole node build.
fn parse_interactivity(
    obj: &serde_json::Map<String, Value>,
) -> (
    Option<jian_ops_schema::state::StateSchema>,
    Option<jian_ops_schema::events::Bindings>,
    Option<jian_ops_schema::events::EventHandlers>,
) {
    let state = obj
        .get("state")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let bindings = obj
        .get("bindings")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let events = obj
        .get("events")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    (state, bindings, events)
}

// ── build_node_from_spec ───────────────────────────────────────────────────────

/// Build a single `PenNode` from the raw JSON spec produced by the vision LLM.
///
/// Faithful port of `buildNodeFromSpec`
/// (`design-validation-fixes.ts:307-372`).
///
/// The insertion index is currently unused; add-child fixes append to the parent.
///
/// Returns `None` when the spec has an unsupported or absent `type` field.
pub(crate) fn build_node_from_spec(
    spec: &Value,
    _index: Option<usize>,
    icon_resolver: &dyn IconResolver,
) -> Option<PenNode> {
    let obj = spec.as_object()?;
    let node_type = obj.get("type")?.as_str()?;

    // Placeholder id — overwritten by InsertSubtree's id-remapping step.
    let placeholder_id = "b3_placeholder".to_string();

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // ── fillColor ─────────────────────────────────────────────────────────────
    let fill_color: Option<String> = obj
        .get("fillColor")
        .and_then(|v| v.as_str())
        .filter(|s| is_valid_hex_color(s))
        .map(|s| s.to_string());

    match node_type {
        "frame" | "group" | "rectangle" | "ellipse" => {
            build_container_node(node_type, placeholder_id, name, obj, fill_color)
        }
        "text" => build_text_node(placeholder_id, name, obj, fill_color),
        "path" => build_path_node(placeholder_id, name, obj, fill_color, icon_resolver),
        _ => None,
    }
}

// ── Container node builder (frame / group / rectangle / ellipse) ──────────────

fn build_container_node(
    node_type: &str,
    id: String,
    name: Option<String>,
    obj: &serde_json::Map<String, Value>,
    fill_color: Option<String>,
) -> Option<PenNode> {
    use jian_ops_schema::node::base::NumberOrExpression;
    use jian_ops_schema::node::container::{AlignItems, JustifyContent, LayoutMode, Padding};

    let base = PenNodeBase {
        id,
        name,
        ..Default::default()
    };

    // Width / height
    let width = obj.get("width").and_then(parse_sizing);
    let height = obj.get("height").and_then(parse_sizing);

    // cornerRadius
    let corner_radius = obj
        .get("cornerRadius")
        .and_then(|v| v.as_f64())
        .map(CornerRadius::Uniform);

    // layout
    let layout = obj
        .get("layout")
        .and_then(|v| v.as_str())
        .and_then(|s| match s {
            "none" => Some(LayoutMode::None),
            "vertical" => Some(LayoutMode::Vertical),
            "horizontal" => Some(LayoutMode::Horizontal),
            _ => None,
        });

    // gap
    let gap = obj
        .get("gap")
        .and_then(|v| v.as_f64())
        .map(NumberOrExpression::Number);

    // padding
    let padding = obj.get("padding").and_then(|v| {
        if let Some(n) = v.as_f64() {
            Some(Padding::Uniform(n))
        } else if let Some(arr) = v.as_array() {
            match arr.len() {
                2 => {
                    let a = arr[0].as_f64()?;
                    let b = arr[1].as_f64()?;
                    Some(Padding::XY([a, b]))
                }
                4 => {
                    let a = arr[0].as_f64()?;
                    let b = arr[1].as_f64()?;
                    let c = arr[2].as_f64()?;
                    let d = arr[3].as_f64()?;
                    Some(Padding::LtrB([a, b, c, d]))
                }
                _ => None,
            }
        } else {
            None
        }
    });

    // alignItems — TS `buildNodeFromSpec` assigns `spec.alignItems` raw
    // (no validation); fold the value through the canonical `from_css` so
    // `stretch`/`baseline`/… are stored (as their canonical variant) rather
    // than dropped.
    let align_items = obj
        .get("alignItems")
        .and_then(|v| v.as_str())
        .and_then(AlignItems::from_css);

    // justifyContent
    let justify_content =
        obj.get("justifyContent")
            .and_then(|v| v.as_str())
            .and_then(|s| match s {
                "start" => Some(JustifyContent::Start),
                "center" => Some(JustifyContent::Center),
                "end" => Some(JustifyContent::End),
                "space_between" => Some(JustifyContent::SpaceBetween),
                "space_around" => Some(JustifyContent::SpaceAround),
                _ => None,
            });

    let fill = fill_color.map(|hex| solid_fill_from_hex(&hex));

    let (state, bindings, events) = parse_interactivity(obj);

    let container = ContainerProps {
        width,
        height,
        layout,
        gap,
        padding,
        justify_content,
        align_items,
        clip_content: None,
        corner_radius,
        fill,
        stroke: None,
        effects: None,
    };

    // All four container types share the same ContainerProps —
    // map to the right PenNode variant.
    let node = match node_type {
        "group" => PenNode::Group(jian_ops_schema::node::GroupNode {
            base,
            container,
            children: None,
            state: state.clone(),
            bindings: bindings.clone(),
            events: events.clone(),
            lifecycle: None,
            semantics: None,
            gestures: None,
            route: None,
        }),
        "rectangle" | "ellipse" => {
            // Ellipse is not a container in jian-ops-schema (no ContainerProps);
            // use Rectangle for both, which is the closest equivalent.
            PenNode::Rectangle(RectangleNode {
                base,
                container,
                children: None,
                state: state.clone(),
                bindings: bindings.clone(),
                events: events.clone(),
                lifecycle: None,
                semantics: None,
                gestures: None,
                route: None,
            })
        }
        _ => PenNode::Frame(FrameNode {
            base,
            container,
            children: None,
            image_search_query: None,
            reusable: None,
            screen: None,
            slot: None,
            state,
            bindings,
            events,
            lifecycle: None,
            semantics: None,
            gestures: None,
            route: None,
        }),
    };
    Some(node)
}

// ── Text node builder ─────────────────────────────────────────────────────────

fn build_text_node(
    id: String,
    name: Option<String>,
    obj: &serde_json::Map<String, Value>,
    fill_color: Option<String>,
) -> Option<PenNode> {
    let base = PenNodeBase {
        id,
        name,
        ..Default::default()
    };

    let content = obj
        .get("content")
        .and_then(|v| v.as_str())
        .map(|s| TextContent::Plain(s.to_string()))
        .unwrap_or_else(|| TextContent::Plain(String::new()));

    let font_size = obj.get("fontSize").and_then(|v| v.as_f64());
    let font_weight = obj
        .get("fontWeight")
        .and_then(|v| v.as_u64())
        .map(|n| FontWeight::Number(n as u32));

    let width = obj.get("width").and_then(parse_sizing);
    let height = obj.get("height").and_then(parse_sizing);

    let fill = fill_color.map(|hex| solid_fill_from_hex(&hex));

    let (state, bindings, events) = parse_interactivity(obj);

    Some(PenNode::Text(TextNode {
        base,
        width,
        height,
        content,
        font_family: None,
        font_size,
        font_weight,
        font_style: None,
        letter_spacing: None,
        line_height: None,
        text_align: None,
        text_align_vertical: None,
        text_growth: None,
        underline: None,
        strikethrough: None,
        fill,
        effects: None,
        state,
        bindings,
        events,
        lifecycle: None,
        semantics: None,
        gestures: None,
        route: None,
    }))
}

// ── Path / icon node builder ──────────────────────────────────────────────────

/// Build a named icon path, or a placeholder when the icon cannot be resolved.
///
/// Default dimensions follow TS: `width = 18, height = 18` when not given.
fn build_path_node(
    id: String,
    name: Option<String>,
    obj: &serde_json::Map<String, Value>,
    fill_color: Option<String>,
    icon_resolver: &dyn IconResolver,
) -> Option<PenNode> {
    let icon = name.as_deref().and_then(|name| icon_resolver.resolve(name));
    let (d, icon_id, style) = match icon {
        Some(icon) => (Some(icon.d), Some(icon.icon_id), icon.style),
        None => (None, None, ResolvedIconStyle::Stroke),
    };
    let base = PenNodeBase {
        id,
        name,
        ..Default::default()
    };

    // Default icon dimensions (TS: `if (!spec.width) node.width = 18`).
    let width = obj
        .get("width")
        .and_then(parse_sizing)
        .or(Some(SizingBehavior::Number(18.0)));
    let height = obj
        .get("height")
        .and_then(parse_sizing)
        .or(Some(SizingBehavior::Number(18.0)));

    let color = fill_color.as_deref().unwrap_or("#64748B");
    let paint = Some(solid_fill_from_hex(color));
    let (fill, stroke) = match style {
        ResolvedIconStyle::Stroke => (
            Some(Vec::new()),
            Some(PenStroke {
                thickness: StrokeThickness::Uniform(2.0),
                align: None,
                join: None,
                cap: None,
                dash_pattern: None,
                dash_offset: None,
                fill: paint,
            }),
        ),
        ResolvedIconStyle::Fill => (paint, None),
    };

    let (state, bindings, events) = parse_interactivity(obj);

    Some(PenNode::Path(PathNode {
        base,
        icon_id,
        d,
        anchors: None,
        closed: None,
        width,
        height,
        fill,
        stroke,
        effects: None,
        state,
        bindings,
        events,
        lifecycle: None,
        semantics: None,
        gestures: None,
        route: None,
    }))
}

// ── Parent snapshot helpers ───────────────────────────────────────────────────

/// Extract the `justifyContent` string from a node before mutation.
pub(crate) fn snapshot_justify(node: &PenNode) -> Option<String> {
    use jian_ops_schema::node::container::JustifyContent;
    let jc = match node {
        PenNode::Frame(n) => n.container.justify_content.as_ref(),
        PenNode::Group(n) => n.container.justify_content.as_ref(),
        PenNode::Rectangle(n) => n.container.justify_content.as_ref(),
        _ => return None,
    };
    jc.map(|j| match j {
        JustifyContent::Start => "start".to_string(),
        JustifyContent::Center => "center".to_string(),
        JustifyContent::End => "end".to_string(),
        JustifyContent::SpaceBetween => "space_between".to_string(),
        JustifyContent::SpaceAround => "space_around".to_string(),
    })
}

/// Extract the `layout` mode string from a node before mutation.
pub(crate) fn snapshot_layout(node: &PenNode) -> Option<String> {
    use jian_ops_schema::node::container::LayoutMode;
    let lm = match node {
        PenNode::Frame(n) => n.container.layout.as_ref(),
        PenNode::Group(n) => n.container.layout.as_ref(),
        PenNode::Rectangle(n) => n.container.layout.as_ref(),
        _ => return None,
    };
    lm.map(|l| match l {
        LayoutMode::None => "none".to_string(),
        LayoutMode::Vertical => "vertical".to_string(),
        LayoutMode::Horizontal => "horizontal".to_string(),
    })
}

/// Return the canonical type string for a `PenNode` variant.
pub(crate) fn node_type_str(node: &PenNode) -> &'static str {
    match node {
        PenNode::Frame(_) => "frame",
        PenNode::Group(_) => "group",
        PenNode::Rectangle(_) => "rectangle",
        PenNode::Ellipse(_) => "ellipse",
        PenNode::Line(_) => "line",
        PenNode::Polygon(_) => "polygon",
        PenNode::Path(_) => "path",
        PenNode::Text(_) => "text",
        PenNode::TextInput(_) => "text_input",
        PenNode::TextArea(_) => "text_area",
        PenNode::Select(_) => "select",
        PenNode::Switch(_) => "switch",
        PenNode::Checkbox(_) => "checkbox",
        PenNode::Slider(_) => "slider",
        PenNode::RadioGroup(_) => "radio_group",
        PenNode::NumberInput(_) => "number_input",
        PenNode::Progress(_) => "progress",
        PenNode::Tabs(_) => "tabs",
        PenNode::Image(_) => "image",
        PenNode::IconFont(_) => "icon_font",
        PenNode::Ref(_) => "ref",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::{ResolvedIcon, SkippedIconResolver};

    #[test]
    fn frame_spec_carries_events_bindings_state() {
        let spec = json!({
            "type": "frame", "name": "card",
            "state": { "count": { "type": "int", "default": 0 } },
            "bindings": { "content": "`Count: ${$app.count}`" },
            "events": { "onTap": [ { "set": { "$app.count": "$app.count + 1" } } ] }
        });
        let node = build_node_from_spec(&spec, None, &SkippedIconResolver).expect("frame builds");
        let PenNode::Frame(f) = node else {
            panic!("expected frame")
        };
        assert!(f.state.is_some(), "state must be carried, not None");
        assert!(f.bindings.is_some(), "bindings must be carried, not None");
        assert!(f.events.is_some(), "events must be carried, not None");
    }

    #[test]
    fn text_spec_carries_bindings() {
        let spec = json!({
            "type": "text", "content": "Count: 0",
            "bindings": { "content": "`Count: ${$app.count}`" }
        });
        let PenNode::Text(t) = build_node_from_spec(&spec, None, &SkippedIconResolver).unwrap()
        else {
            panic!("expected text")
        };
        assert!(t.bindings.is_some());
    }

    #[test]
    fn node_without_interactivity_yields_none_fields() {
        // No state/bindings/events keys — all three fields must be None (no spurious empties).
        let spec = json!({ "type": "rectangle", "name": "box", "width": 100.0, "height": 50.0 });
        let PenNode::Rectangle(r) = build_node_from_spec(&spec, None, &SkippedIconResolver).unwrap()
        else {
            panic!("expected rectangle")
        };
        assert!(r.state.is_none(), "state must be None when absent");
        assert!(r.bindings.is_none(), "bindings must be None when absent");
        assert!(r.events.is_none(), "events must be None when absent");
    }

    #[test]
    fn malformed_events_json_yields_none_gracefully() {
        // Malformed events block — node must still build, events field must be None.
        let spec = json!({
            "type": "frame", "name": "card",
            "events": "this is not a valid EventHandlers object"
        });
        let node = build_node_from_spec(&spec, None, &SkippedIconResolver)
            .expect("frame still builds despite bad events");
        let PenNode::Frame(f) = node else {
            panic!("expected frame")
        };
        assert!(f.events.is_none(), "malformed events must degrade to None");
    }

    #[test]
    fn path_spec_carries_events() {
        let spec = json!({
            "type": "path", "name": "icon",
            "events": { "onTap": [ { "set": { "$app.selected": "true" } } ] }
        });
        let PenNode::Path(p) = build_node_from_spec(&spec, None, &SkippedIconResolver).unwrap()
        else {
            panic!("expected path")
        };
        assert!(p.events.is_some(), "events must be carried on path nodes");
    }

    struct TestIcon(ResolvedIconStyle);

    impl IconResolver for TestIcon {
        fn resolve(&self, name: &str) -> Option<ResolvedIcon> {
            assert_eq!(name, "test-icon");
            Some(ResolvedIcon {
                d: "M0 0 L10 0 L0 10 Z".into(),
                icon_id: "test:test-icon".into(),
                style: self.0,
            })
        }
    }

    #[test]
    fn path_spec_uses_resolved_geometry_and_paint_style() {
        let spec = json!({"type": "path", "name": "test-icon", "fillColor": "#123456"});
        for style in [ResolvedIconStyle::Stroke, ResolvedIconStyle::Fill] {
            let PenNode::Path(path) = build_node_from_spec(&spec, None, &TestIcon(style)).unwrap()
            else {
                panic!("expected path");
            };
            assert_eq!(path.d.as_deref(), Some("M0 0 L10 0 L0 10 Z"));
            assert_eq!(path.icon_id.as_deref(), Some("test:test-icon"));
            let paint = Some(solid_fill_from_hex("#123456"));
            match style {
                ResolvedIconStyle::Stroke => {
                    let stroke = path.stroke.expect("stroke paint");
                    assert_eq!(stroke.thickness, StrokeThickness::Uniform(2.0));
                    assert_eq!(stroke.fill, paint);
                    assert_eq!(path.fill, Some(Vec::new()));
                }
                ResolvedIconStyle::Fill => {
                    assert!(path.stroke.is_none());
                    assert_eq!(path.fill, paint);
                }
            }
        }
    }

    #[test]
    fn path_spec_keeps_placeholder_when_name_is_missing_or_unresolved() {
        let cases: [(_, &dyn IconResolver); 2] = [
            (json!({"type": "path"}), &TestIcon(ResolvedIconStyle::Fill)),
            (json!({"type": "path", "name": "unknown"}), &SkippedIconResolver),
        ];
        for (spec, resolver) in cases {
            let PenNode::Path(path) = build_node_from_spec(&spec, None, resolver).unwrap() else {
                panic!("expected placeholder path");
            };
            assert!(path.d.is_none());
            assert!(path.icon_id.is_none());
            assert_eq!(path.fill, Some(Vec::new()));
            let stroke = path.stroke.expect("placeholder stroke");
            assert_eq!(stroke.thickness, StrokeThickness::Uniform(2.0));
            assert_eq!(stroke.fill, Some(solid_fill_from_hex("#64748B")));
        }
    }

    #[test]
    fn group_spec_carries_state() {
        let spec = json!({
            "type": "group", "name": "grp",
            "state": { "open": { "type": "bool", "default": false } }
        });
        let PenNode::Group(g) = build_node_from_spec(&spec, None, &SkippedIconResolver).unwrap()
        else {
            panic!("expected group")
        };
        assert!(g.state.is_some(), "state must be carried on group nodes");
    }
}
