use runelink_client::requests;
use runelink_types::{
    ServerChannelRef,
    document::{Document, DocumentUpdate},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{Effect, Result, Session, Tool, text::Text};

/// Read the text of a document, which is Markdown.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadDocument {
    /// From `list_channels`, of a channel of kind `document`.
    channel_ref: Text<ServerChannelRef>,
}

impl Tool for ReadDocument {
    const NAME: &'static str = "read_document";
    const EFFECT: Effect = Effect::Read;
    type Output = Document;

    async fn run(self, session: &Session) -> Result<Document> {
        Ok(requests::channels::fetch_document(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
        )
        .await?)
    }
}

/// Replace the whole text of a document, which only its server's admins can.
/// Read all of it first, as anything you leave out is lost. If this fails
/// because the document changed, read it again and redo your edit on the new
/// text.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDocument {
    /// From `list_channels`, of a channel of kind `document`.
    channel_ref: Text<ServerChannelRef>,
    /// The new text, as Markdown.
    body: String,
    /// The exact `updated_at` of the text you edited, from `read_document` or
    /// your last `update_document`.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
}

#[derive(Serialize)]
pub struct UpdatedDocument {
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl Tool for UpdateDocument {
    const NAME: &'static str = "update_document";
    const EFFECT: Effect = Effect::Destroy;
    type Output = UpdatedDocument;

    async fn run(self, session: &Session) -> Result<UpdatedDocument> {
        let document = requests::channels::update_document(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &DocumentUpdate {
                expected_updated_at: self.updated_at,
                body: self.body,
            },
        )
        .await?;
        Ok(UpdatedDocument {
            updated_at: document.updated_at,
        })
    }
}
