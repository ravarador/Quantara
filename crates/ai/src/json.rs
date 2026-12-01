//! JSON whose objects keep the order they were built in.
//!
//! The model writes an answer's properties in the order the schema lists them (Doc 6, 6.5), so the stock and the
//! strategy must come before the explanation. `serde_json::Value` sorts object keys unless serde_json's
//! `preserve_order` feature is on, and a feature is switched on for every crate in a build: it would change the
//! key order, and so the text and the hashes, of every `Value` the service writes. The schemas and the request
//! body are built with this type instead, and serde_json is left as it is.

use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Number, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Json>),
    /// Keys in the order they were added, each once.
    Object(Vec<(String, Json)>),
}

static NULL: Json = Json::Null;

impl Json {
    /// An object from its keys and values, in order. A repeated key keeps its first place and its last value.
    pub fn object<'a>(pairs: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
        let mut o = Json::Object(Vec::new());
        for (k, v) in pairs {
            o.set(k, v);
        }
        o
    }

    /// A list of strings, for an `enum` or a `required`.
    pub fn strings<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> Json {
        Json::Array(items.into_iter().map(|s| Json::from(s.as_ref())).collect())
    }

    /// Sets a key of an object: in place when it is there, at the end when it isn't. Does nothing to a non-object.
    pub fn set(&mut self, key: &str, value: Json) {
        if let Json::Object(pairs) = self {
            match pairs.iter_mut().find(|(k, _)| k == key) {
                Some((_, v)) => *v = value,
                None => pairs.push((key.to_string(), value)),
            }
        }
    }

    /// Takes a key out of an object, keeping the others in order.
    pub fn remove(&mut self, key: &str) -> Option<Json> {
        match self {
            Json::Object(pairs) => {
                let i = pairs.iter().position(|(k, _)| k == key)?;
                Some(pairs.remove(i).1)
            }
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// An object's keys, in order.
    pub fn keys(&self) -> Vec<&str> {
        match self {
            Json::Object(pairs) => pairs.iter().map(|(k, _)| k.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    /// The same JSON as a `serde_json::Value`, for checks that don't depend on key order.
    pub fn to_value(&self) -> Value {
        match self {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => Value::Number(n.clone()),
            Json::String(s) => Value::String(s.clone()),
            Json::Array(items) => Value::Array(items.iter().map(Json::to_value).collect()),
            Json::Object(pairs) => Value::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_value()))
                    .collect(),
            ),
        }
    }

    /// The JSON text, keys in order.
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).expect("JSON built from values always serializes")
    }
}

impl std::ops::Index<&str> for Json {
    type Output = Json;

    /// The value under `key`, or null.
    fn index(&self, key: &str) -> &Json {
        self.get(key).unwrap_or(&NULL)
    }
}

impl std::ops::Index<usize> for Json {
    type Output = Json;

    /// The item at `i` of an array, or null.
    fn index(&self, i: usize) -> &Json {
        match self {
            Json::Array(items) => items.get(i).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl From<&str> for Json {
    fn from(s: &str) -> Json {
        Json::String(s.to_string())
    }
}

impl From<String> for Json {
    fn from(s: String) -> Json {
        Json::String(s)
    }
}

impl From<bool> for Json {
    fn from(b: bool) -> Json {
        Json::Bool(b)
    }
}

impl From<u32> for Json {
    fn from(n: u32) -> Json {
        Json::Number(n.into())
    }
}

impl From<Vec<Json>> for Json {
    fn from(items: Vec<Json>) -> Json {
        Json::Array(items)
    }
}

impl PartialEq<&str> for Json {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Json::String(s) if s == other)
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Null => s.serialize_unit(),
            Json::Bool(b) => s.serialize_bool(*b),
            Json::Number(n) => n.serialize(s),
            Json::String(text) => s.serialize_str(text),
            Json::Array(items) => {
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Json::Object(pairs) => {
                let mut map = s.serialize_map(Some(pairs.len()))?;
                for (k, v) in pairs {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_keep_the_order_they_were_built_in() {
        let mut o = Json::object([
            ("zebra", Json::from(1u32)),
            ("apple", Json::from("a")),
            ("mango", Json::Array(vec![Json::Null, Json::from(true)])),
        ]);
        assert_eq!(
            o.to_text(),
            r#"{"zebra":1,"apple":"a","mango":[null,true]}"#
        );
        // A key set again keeps its place.
        o.set("zebra", Json::from("z"));
        o.set("kiwi", Json::Object(Vec::new()));
        assert_eq!(o.keys(), ["zebra", "apple", "mango", "kiwi"]);
        assert_eq!(o["zebra"], "z");
        assert_eq!(o["mango"][1], Json::Bool(true));
        assert_eq!(o["missing"][3], Json::Null);
        // serde_json's own Value sorts the keys, which is why this type exists.
        assert_eq!(
            serde_json::to_string(&o.to_value()).unwrap(),
            r#"{"apple":"a","kiwi":{},"mango":[null,true],"zebra":"z"}"#
        );
    }

    #[test]
    fn text_escapes_like_serde_json() {
        let o = Json::object([("quote \" and \\", Json::from("line\nbreak é"))]);
        let text = o.to_text();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back, o.to_value());
        assert_eq!(text, serde_json::to_string(&o.to_value()).unwrap());
    }
}
