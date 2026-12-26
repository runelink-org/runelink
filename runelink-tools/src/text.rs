use std::{borrow::Cow, fmt, str::FromStr};

use runelink_types::{Host, MessageRef, ids::ResourceRef};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::Error;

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

/// A value, or none if it is empty.
pub struct OrNone<T>(pub Option<T>);

impl<T: FromStr> FromStr for OrNone<T> {
    type Err = T::Err;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(if s.is_empty() { None } else { Some(s.parse()?) }))
    }
}

/// The ID of the resource that the argument `name` refers to, for requests that
/// expect it on `host` and so only take its ID.
pub fn id_on<Id>(
    host: &Host,
    name: &str,
    resource: ResourceRef<Id>,
) -> crate::Result<Id> {
    if resource.host != *host {
        return Err(Error::InvalidArguments(format!(
            "{name}: expected one on {host}, not {}",
            resource.host
        )));
    }
    Ok(resource.id)
}

/// A message, as `id@host`, or an RFC 3339 time.
pub enum Position {
    Message(MessageRef),
    Time(OffsetDateTime),
}

impl FromStr for Position {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.contains('@') {
            return s.parse().map(Self::Message);
        }
        OffsetDateTime::parse(s, &Rfc3339)
            .map(Self::Time)
            .map_err(|_| "expected a message_ref or an RFC 3339 time")
    }
}
