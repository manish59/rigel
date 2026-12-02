use std::collections::HashSet;

use prost_reflect::{FieldDescriptor, Kind, MessageDescriptor};
use serde_json::{Map, Value, json};

/// Generate an example request JSON for a message descriptor (for the editor).
///
/// Recursive types stop after a small depth; oneofs show their first member.
pub fn example_json(desc: &MessageDescriptor) -> Value {
    message_example(desc, 0)
}

const MAX_DEPTH: usize = 3;

fn message_example(desc: &MessageDescriptor, depth: usize) -> Value {
    if let Some(v) = well_known(desc) {
        return v;
    }
    if depth >= MAX_DEPTH {
        return json!({});
    }
    let mut out = Map::new();
    let mut seen_oneofs = HashSet::new();
    for f in desc.fields() {
        if let Some(o) = f.containing_oneof()
            && !o.is_synthetic()
            && !seen_oneofs.insert(o.name().to_string())
        {
            continue;
        }
        out.insert(f.json_name().to_string(), field_example(&f, depth));
    }
    Value::Object(out)
}

fn field_example(f: &FieldDescriptor, depth: usize) -> Value {
    if f.is_map() {
        if let Kind::Message(entry) = f.kind()
            && let Some(vf) = entry.get_field_by_name("value")
        {
            let mut m = Map::new();
            m.insert("key".into(), kind_example(&vf.kind(), depth + 1));
            return Value::Object(m);
        }
        return json!({});
    }
    let one = kind_example(&f.kind(), depth + 1);
    if f.is_list() { json!([one]) } else { one }
}

fn kind_example(k: &Kind, depth: usize) -> Value {
    match k {
        Kind::Double | Kind::Float => json!(0.0),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 | Kind::Uint32 | Kind::Fixed32 => json!(0),
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 | Kind::Uint64 | Kind::Fixed64 => json!("0"),
        Kind::Bool => json!(false),
        Kind::String | Kind::Bytes => json!(""),
        Kind::Enum(e) => e
            .values()
            .next()
            .map_or(json!(0), |v| json!(v.name().to_string())),
        Kind::Message(m) => message_example(m, depth),
    }
}

fn well_known(desc: &MessageDescriptor) -> Option<Value> {
    Some(match desc.full_name() {
        "google.protobuf.Timestamp" => json!("1970-01-01T00:00:00Z"),
        "google.protobuf.Duration" => json!("0s"),
        "google.protobuf.Struct" => json!({}),
        "google.protobuf.Value" => Value::Null,
        "google.protobuf.ListValue" => json!([]),
        "google.protobuf.FieldMask" => json!(""),
        "google.protobuf.Empty" => json!({}),
        "google.protobuf.Any" => json!({"@type": ""}),
        "google.protobuf.DoubleValue" | "google.protobuf.FloatValue" => json!(0.0),
        "google.protobuf.Int32Value" | "google.protobuf.UInt32Value" => json!(0),
        "google.protobuf.Int64Value" | "google.protobuf.UInt64Value" => json!("0"),
        "google.protobuf.BoolValue" => json!(false),
        "google.protobuf.StringValue" | "google.protobuf.BytesValue" => json!(""),
        _ => return None,
    })
}
