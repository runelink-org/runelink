//! Tools that let AI models act on Runelink as a user.
//!
//! They are only described and run here, so that anything that gives tools to a
//! model can use them, such as a host's MCP endpoint.

use std::borrow::Cow;

use reqwest::StatusCode;
use runelink_types::{
    Host, NewMessage, UserRef, asset::AssetId, message::MessageIdempotencyKey,
    metadata::Metadata,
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
    /// Where the API is reached from outside, such as in the URLs of the host's
    /// own files, which tools reach at `api_url` instead.
    pub public_api_url: String,
    /// For the URLs of other files, which peer hosts choose, so it must not
    /// reach private addresses that they shouldn't.
    pub file_client: reqwest::Client,
    pub access_token: String,
    pub user_ref: UserRef,
}

impl Session {
    /// Where to reach a file that has the URL, which `host` gave, and with
    /// which client.
    fn file_location<'a>(
        &self,
        host: &Host,
        url: &'a str,
    ) -> (&reqwest::Client, Cow<'a, str>) {
        // Only this host can give URLs that reach it from within
        if *host == self.user_ref.host
            && let Some(path) = url.strip_prefix(&self.public_api_url)
        {
            return (&self.client, format!("{}{path}", self.api_url).into());
        }
        (&self.file_client, url.into())
    }

    fn new_message(
        &self,
        body: String,
        attachments: Vec<AssetId>,
        metadata: Option<Metadata>,
        idempotency_key: Option<Text<MessageIdempotencyKey>>,
    ) -> NewMessage {
        NewMessage {
            author: self.user_ref.clone(),
            body,
            reply_to: None,
            metadata,
            attachments,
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

/// A part of a tool's result.
#[derive(Clone, Debug)]
pub enum Content {
    /// Usually JSON.
    Text(String),
    Image {
        content_type: &'static str,
        data: Vec<u8>,
    },
}

impl Content {
    fn json(output: &impl serde::Serialize) -> Result<Self> {
        let json = serde_json::to_string(output)
            .map_err(runelink_client::Error::from)?;
        Ok(Self::Text(json))
    }
}

/// Why a tool call failed, worded for the model.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("There is no tool named {0}")]
    UnknownTool(String),
    #[error("Invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("The attachment doesn't exist, or you can't read it")]
    NoAttachment,
    #[error("The attachment's host answered with status {0}")]
    FileStatus(StatusCode),
    #[error("The attachment's host couldn't be reached")]
    FileUnreachable,
    #[error("{}", client_error_message(.0))]
    Client(#[from] runelink_client::Error),
}

impl Error {
    /// Why a file couldn't be sent or downloaded. Other hosts have them, whose
    /// own words must not reach models as if they were of the user's host.
    fn file(error: runelink_client::Error) -> Self {
        match error {
            runelink_client::Error::Status(status, _) => {
                Self::FileStatus(status)
            }
            _ => Self::FileUnreachable,
        }
    }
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

    fn content(output: Self::Output) -> Result<Vec<Content>> {
        Ok(vec![Content::json(&output)?])
    }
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
) -> Result<Vec<Content>> {
    T::content(parse::<T>(arguments)?.run(session).await?)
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
    fn only_the_users_host_gives_urls_that_reach_it_from_within() {
        let session = Session {
            client: reqwest::Client::new(),
            api_url: "http://127.0.0.1:7000".into(),
            public_url: "https://example.com".into(),
            public_api_url: "https://example.com:7000".into(),
            file_client: reqwest::Client::new(),
            access_token: String::new(),
            user_ref: "alice@example.com".parse().expect("valid"),
        };
        let file = "https://example.com:7000/asset_files/1";
        let within = "http://127.0.0.1:7000/asset_files/1";
        let elsewhere = "https://files.example.com/1";
        for (host, url, expected) in [
            ("example.com", file, within),
            ("evil.com", file, file),
            ("example.com", elsewhere, elsewhere),
        ] {
            let host = host.parse().expect("valid");
            let (_, found) = session.file_location(&host, url);
            assert_eq!(found, expected, "{host} {url}");
        }
    }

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
