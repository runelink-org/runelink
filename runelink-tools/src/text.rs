use std::{borrow::Cow, fmt, str::FromStr};

use runelink_types::MessagePagePosition;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// A value that models see as text, such as a reference as `id@host`, which is
/// easier for them to pass on than an object.
pub struct Text<T>(pub T);

impl<T: fmt::Display> Serialize for Text<T> {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de, T: FromStr<Err: fmt::Display>> Deserialize<'de> for Text<T> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        match text.parse() {
            Ok(value) => Ok(Self(value)),
            Err(error) => Err(de::Error::custom(format!("`{text}`: {error}"))),
        }
    }
}

impl<T> JsonSchema for Text<T> {
    fn schema_name() -> Cow<'static, str> {
        "Text".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string" })
    }
}

/// A message, as `id@host`, or an RFC 3339 time.
pub struct Position(pub MessagePagePosition);

impl FromStr for Position {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.contains('@') {
            let message_ref: runelink_types::MessageRef = s.parse()?;
            return Ok(Self(MessagePagePosition::Message(message_ref.id)));
        }
        OffsetDateTime::parse(s, &Rfc3339)
            .map(|time| Self(MessagePagePosition::Time(time)))
            .map_err(|_| "expected a message_ref or an RFC 3339 time")
    }
}
