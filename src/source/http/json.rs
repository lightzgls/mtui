//! Reads YouTube's replies without the parts MTUI never looks at.
//!
//! A reply takes about fifteen times its size once it is a tree of [`Value`]s,
//! and most of that is the menu of every song, repeated for each one. Leaving
//! those out while reading keeps long pages within MTUI's memory limit.

use anyhow::Result;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// Never read anywhere. Of the menus, only `menuServiceItemRenderer` is: it
/// carries what is needed to edit a playlist.
const UNUSED: &[&str] = &[
    "accessibility", "accessibilityData", "clickTrackingParams", "loggingContext", "menuNavigationItemRenderer",
    "modalEndpoint", "queueAddEndpoint", "toggleMenuServiceItemRenderer", "trackingParams",
];

/// Reads a page, leaving out what no page needs.
pub(in crate::source) fn page(raw: &[u8]) -> Result<Value> {
    read(raw, &[])
}

/// The same while the page arrives, leaving out `more` as well.
pub(super) fn read(raw: impl std::io::Read, more: &[&str]) -> Result<Value> {
    let mut reader = serde_json::Deserializer::from_reader(raw);
    let value = Pruned(more).deserialize(&mut reader)?;
    reader.end()?;
    Ok(value)
}

#[derive(Clone, Copy)]
struct Pruned<'a>(&'a [&'a str]);

impl<'de> DeserializeSeed<'de> for Pruned<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, reader: D) -> Result<Value, D::Error> {
        reader.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Pruned<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("a JSON value") }
    fn visit_unit<E>(self) -> Result<Value, E> { Ok(Value::Null) }
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> { Ok(value.into()) }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> { Ok(value.into()) }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> { Ok(value.into()) }
    fn visit_f64<E>(self, value: f64) -> Result<Value, E> { Ok(value.into()) }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> { Ok(value.into()) }
    fn visit_string<E>(self, value: String) -> Result<Value, E> { Ok(value.into()) }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        while let Some(item) = items.next_element_seed(self)? { list.push(item); }
        Ok(list.into())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = fields.next_key::<String>()? {
            if UNUSED.contains(&key.as_str()) || self.0.contains(&key.as_str()) {
                fields.next_value::<IgnoredAny>()?;
            } else {
                map.insert(key, fields.next_value_seed(self)?);
            }
        }
        Ok(map.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_never_read_is_left_out() {
        let raw = r#"{"a":[1,-2,2.5,true,null,"\u00e9\n"],"trackingParams":"x","menu":{"menuRenderer":{"items":[
            {"menuNavigationItemRenderer":{"text":"Go to album"}},
            {"menuServiceItemRenderer":{"serviceEndpoint":{"playlistEditEndpoint":{"actions":[]}}}}]}}}"#;
        let expected = serde_json::json!({"a":[1,-2,2.5,true,null,"\u{e9}\n"],"menu":{"menuRenderer":{"items":[
            {}, {"menuServiceItemRenderer":{"serviceEndpoint":{"playlistEditEndpoint":{"actions":[]}}}}]}}});
        assert_eq!(page(raw.as_bytes()).unwrap(), expected);
        assert_eq!(read(raw.as_bytes(), &["menu"]).unwrap(), serde_json::json!({"a": expected["a"]}));
    }

    #[test]
    fn broken_replies_are_still_refused() {
        for raw in ["", "{", "{\"a\":1} x", "[1,]", "<html>"] {
            assert!(page(raw.as_bytes()).is_err(), "{raw}");
        }
        assert!(page("[".repeat(100_000).as_bytes()).is_err(), "nesting has a limit");
    }
}
