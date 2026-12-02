//! A YAML value that keeps the position of each value and key. The parser builds these, and
//! the shape checks point their findings at them.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_saphyr::Spanned;

/// A YAML value, without the spans of its children. Children are [`Spanned`] where they are
/// stored.
#[derive(Debug)]
pub enum Node {
    /// A string.
    Text(String),
    /// A mapping, in file order.
    Map(Vec<Entry>),
    /// A sequence.
    List(Vec<Spanned<Node>>),
    /// A number, a boolean, or null.
    Other(serde_json::Value),
}

impl Node {
    /// A short name for the kind of value, for messages such as "found a list".
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Map(_) => "a map",
            Self::List(_) => "a list",
            Self::Other(serde_json::Value::Bool(_)) => "a boolean",
            Self::Other(serde_json::Value::Number(_)) => "a number",
            Self::Other(_) => "nothing",
        }
    }
}

/// One `key: value` pair. The key and the value each carry their own position.
#[derive(Debug)]
pub struct Entry {
    /// The key text and where it is.
    pub key: Spanned<String>,
    /// The value and where it is.
    pub value: Spanned<Node>,
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a YAML value")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Node, E> {
        Ok(Node::Text(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Node, E> {
        Ok(Node::Text(value))
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Value::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Value::from(value)))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Value::from(value)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Number::from_f64(value).map_or(
            serde_json::Value::Null,
            serde_json::Value::Number,
        )))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Value::Null))
    }

    fn visit_none<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Other(serde_json::Value::Null))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries = Vec::new();
        while let Some((key, value)) = map.next_entry::<Spanned<String>, Spanned<Node>>()? {
            entries.push(Entry { key, value });
        }
        Ok(Node::Map(entries))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Spanned<Node>>()? {
            items.push(item);
        }
        Ok(Node::List(items))
    }
}
