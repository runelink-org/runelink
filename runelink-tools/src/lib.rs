//! Tools that let AI models act on Runelink as a user.
//!
//! They are only described and run here, so that anything that gives tools to a
//! model can use them, such as a host's MCP endpoint.

use reqwest::StatusCode;
use runelink_types::{
    NewMessage, UserRef, message::MessageIdempotencyKey, metadata::Metadata,
};
use schemars::{
    Schema,
    generate::SchemaSettings,
    transform::{AddNullable, RecursiveTransform},
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

mod text;
mod tools;

pub use tools::{call, definitions};

use text::Text;

/// The user that tools act as, through their home host.
pub struct Session {
    pub client: reqwest::Client,
    pub api_url: String,
    /// Where the user's host is reached from outside, and apps send users to.
    pub public_url: String,
    pub access_token: String,
    pub user_ref: UserRef,
}

impl Session {
    fn new_message(
        &self,
        body: String,
        metadata: Option<Metadata>,
        idempotency_key: Option<Text<MessageIdempotencyKey>>,
    ) -> NewMessage {
        NewMessage {
            author: self.user_ref.clone(),
            body,
            reply_to: None,
            metadata,
            attachments: Vec::new(),
            idempotency_key: idempotency_key.map(|key| key.0),
            profile_id: None,
            displayed_created_at: None,
        }
    }
}

/// What a model needs to know to call a tool.
#[derive(Clone, Debug)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: String,
    /// The JSON Schema of the tool's arguments.
    pub input_schema: Map<String, Value>,
    pub effect: Effect,
}

/// What calling a tool does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing.
    Read,
    /// Creates something, and again if it is repeated.
    Create,
    /// Changes something, which repeating it leaves as it is.
    Update,
    /// Overwrites or deletes something, which repeating it leaves as it is.
    Destroy,
    /// Overwrites something, and again if it is repeated.
    Replace,
}

/// Why a tool call failed, worded for the model.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("There is no tool named {0}")]
    UnknownTool(String),
    #[error("Invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("{}", client_error_message(.0))]
    Client(#[from] runelink_client::Error),
}

type Result<T> = std::result::Result<T, Error>;

/// A tool's arguments, whose documentation is the tool's description.
trait Tool: DeserializeOwned + schemars::JsonSchema {
    const NAME: &'static str;
    const EFFECT: Effect;
    type Output: serde::Serialize;

    fn run(
        self,
        session: &Session,
    ) -> impl Future<Output = Result<Self::Output>> + Send;
}

/// Models only need to know which arguments they can leave out, so the rest
/// would only take up their context.
fn shorten(schema: &mut Schema) {
    for key in ["default", "format", "nullable", "additionalProperties"] {
        schema.remove(key);
    }
    if let Some(Value::Array(options)) = schema.get_mut("enum") {
        options.retain(|option| !option.is_null());
    }
}

fn define<T: Tool>() -> ToolDefinition {
    // Some clients don't follow references in schemas
    let settings = SchemaSettings::draft2020_12().with(|settings| {
        settings.inline_subschemas = true;
        settings.meta_schema = None;
        settings.transforms.push(Box::new(AddNullable::default()));
        settings
            .transforms
            .push(Box::new(RecursiveTransform(shorten)));
    });
    let mut schema = settings.into_generator().into_root_schema_for::<T>();
    let input_schema = schema.ensure_object();
    input_schema.remove("title");
    // Some clients need them even if there are none
    input_schema
        .entry("properties")
        .or_insert_with(|| json!({}));
    let description = match input_schema.remove("description") {
        Some(Value::String(description)) => description,
        _ => String::new(),
    };
    ToolDefinition {
        name: T::NAME,
        description,
        input_schema: std::mem::take(input_schema),
        effect: T::EFFECT,
    }
}

fn parse<T: Tool>(mut arguments: Map<String, Value>) -> Result<T> {
    // Some clients send null for what a model leaves out
    arguments.retain(|_, value| !value.is_null());
    serde_path_to_error::deserialize(Value::Object(arguments))
        .map_err(|error| Error::InvalidArguments(error.to_string()))
}

async fn run<T: Tool>(
    session: &Session,
    arguments: Map<String, Value>,
) -> Result<String> {
    let output = parse::<T>(arguments)?.run(session).await?;
    Ok(serde_json::to_string(&output).map_err(runelink_client::Error::from)?)
}

/// Hosts explain errors in JSON, which only needs its message here.
fn client_error_message(error: &runelink_client::Error) -> String {
    let (status, body) = match error {
        runelink_client::Error::Status(status, body) => (status, body),
        // These name the URL of the API
        runelink_client::Error::Reqwest(_) => {
            return "Got no valid answer from the host".into();
        }
        _ => return error.to_string(),
    };
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| Some(body.get("error")?.as_str()?.to_string()));
    match message {
        Some(message) => message,
        None if *status == StatusCode::NOT_FOUND => "Not found".into(),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_are_described_to_models() {
        for tool in definitions() {
            assert!(!tool.description.is_empty(), "{}", tool.name);
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
            assert!(tool.input_schema["properties"].is_object());
            let schema =
                serde_json::to_string(&tool.input_schema).expect("valid JSON");
            assert!(!schema.contains("$ref"), "{}: {schema}", tool.name);
            assert!(!schema.contains("null"), "{}: {schema}", tool.name);
        }
    }
}
