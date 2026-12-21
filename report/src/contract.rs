use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::fmt;

struct Unique(Value);
struct Reader;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Reader)
    }
}
impl<'de> Visitor<'de> for Reader {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value without repeated fields")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut items = serde_json::Map::new();
        while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
            if items.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate field"));
            }
        }
        Ok(Unique(Value::Object(items)))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        let mut items = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            items.push(value);
        }
        Ok(Unique(Value::Array(items)))
    }
    fn visit_str<E>(self, v: &str) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_unit<E>(self) -> Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
}

fn in_range(n: u64, min: &Value, max: &Value) -> bool {
    min.as_u64().is_none_or(|m| n >= m) && max.as_u64().is_none_or(|m| n <= m)
}

fn required(value: &Value, keys: &Value) -> bool {
    keys.as_array().is_none_or(|a| {
        a.iter()
            .all(|k| k.as_str().is_some_and(|key| value.get(key).is_some()))
    })
}

fn shape(root: &Value, s: &Value, v: &Value) -> bool {
    if let Some(choices) = s["oneOf"].as_array() {
        return choices
            .iter()
            .filter(|choice| shape(root, choice, v))
            .count()
            == 1;
    }
    if let Some(expected) = s.get("const") {
        return v == expected;
    }
    if let Some(items) = s["enum"].as_array() {
        return items.contains(v);
    }
    if let Some(path) = s["$ref"].as_str().and_then(|p| p.strip_prefix('#'))
        && s.get("type").is_none()
    {
        return root
            .pointer(path)
            .is_some_and(|child| shape(root, child, v));
    }
    let kind = |name: &str| match name {
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => v.is_u64() || v.is_i64(),
        "boolean" => v.is_boolean(),
        "string" => v.is_string(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => false,
    };
    let ty = &s["type"];
    if !ty.as_str().is_some_and(kind)
        && !ty
            .as_array()
            .is_some_and(|ts| ts.iter().any(|t| t.as_str().is_some_and(kind)))
    {
        return false;
    }
    match v {
        Value::Object(map) => {
            required(v, &s["required"])
                && map.iter().all(|(k, item)| {
                    required(v, &s["dependentRequired"][k])
                        && s["properties"]
                            .get(k)
                            .is_some_and(|child| shape(root, child, item))
                })
        }
        Value::Array(items) => {
            in_range(items.len() as u64, &s["minItems"], &s["maxItems"])
                && items.iter().all(|i| shape(root, &s["items"], i))
        }
        Value::Number(n) => n.as_f64().is_some_and(|x| {
            s["minimum"].as_f64().is_none_or(|m| x >= m)
                && s["maximum"].as_f64().is_none_or(|m| x <= m)
                && s["exclusiveMinimum"].as_f64().is_none_or(|m| x > m)
        }),
        Value::String(text) => {
            in_range(text.len() as u64, &s["minLength"], &s["maxLength"])
                && s["pattern"].as_str().is_none_or(|pattern| {
                    regex_lite::Regex::new(pattern).is_ok_and(|re| re.is_match(text))
                })
        }
        _ => true,
    }
}
pub fn read(text: &str) -> Option<(Value, bool)> {
    let Unique(value) = serde_json::from_str(text).ok()?;
    let mut schema: Value = serde_json::from_str(include_str!("../compare.v1.json")).ok()?;
    let pipeline = value.get("v").is_some();
    if pipeline {
        let mut checks = schema
            .pointer("/$defs/policy/properties/percentiles")?
            .clone();
        checks["minItems"] = json!(0);
        let count = json!({"type":"integer","minimum":1});
        let token = json!({"type":"string","pattern":"^[a-zA-Z0-9._-]{1,128}$"});
        let window = json!({"type":"object","additionalProperties":false,"required":["run","start","end"],"properties":{"run":token,"start":{"type":"integer","minimum":0},"end":count}});
        let props = json!({"v":{"const":2},"source":{"const":"pipeline"},"status":{"enum":["pass","inconclusive","regression"]},"run":token,"profile":token,"route":{"type":"string","maxLength":512,"minLength":1},"window":window,"history":{"oneOf":[window,{"type":"null"}]},"baseline":{"$ref":"#/$defs/tally"},"candidate":{"$ref":"#/$defs/tally"},"floor":count,"max_age_s":count,"max_delta_pp":{"type":"string","pattern":"^[0-9]+([.][0-9]+)?$"},"percentiles":checks});
        schema = json!({"$defs":schema["$defs"],"oneOf":[{"const":{"v":2,"source":"pipeline","status":"inconclusive"}},{"type":"object","additionalProperties":false,"required":props.as_object()?.keys().collect::<Vec<_>>(),"properties":props}]});
    }
    shape(&schema, &schema, &value).then_some((value, pipeline))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_field_diagnostic_names_the_wire_constraint() {
        let expected: &dyn de::Expected = &Reader;
        assert_eq!(expected.to_string(), "a JSON value without repeated fields");
    }
}
