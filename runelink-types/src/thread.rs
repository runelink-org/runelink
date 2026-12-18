use serde::{Deserialize, Serialize};
use std::fmt;
use time::OffsetDateTime;

use crate::{
    host::Host,
    ids::{ServerChannelId, ServerId, ServerRef},
    ids::{TextChannelId, TextChannelRef},
    message::{Message, MessageId, MessageReplyPreview, NewMessage},
    metadata::Metadata,
    read_position::MessagePosition,
    user::User,
};

pub use crate::ids::{ServerThreadId, ServerThreadRef};

/// How many characters of the starter message an untitled thread shows as its
/// title.
const UNTITLED_THREAD_TITLE_LENGTH: usize = 100;

/// A thread: a conversation beneath a parent server channel, kept out of the
/// category tree, with its own text channel on the same host. Its text channel
/// belongs to its server, as its parent's does, so access follows the server.
/// Threads in text channels start from a message in the parent's text channel,
/// which stays there.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerThread {
    pub id: ServerThreadId,
    /// The host of the thread's server.
    pub host: Host,
    pub server_id: ServerId,
    pub parent_channel_id: ServerChannelId,
    /// The text channel that holds its messages.
    pub text_channel_id: TextChannelId,
    /// The message in the parent's text channel that it started from, if any.
    pub starter_message_id: Option<MessageId>,
    /// The starter message as it is now, while it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_preview: Option<MessageReplyPreview>,
    /// Without one, clients show the start of the starter message instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who started it, unless they were deleted.
    pub creator: Option<User>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// Archived threads take no new messages until they are reopened.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub archived_at: Option<OffsetDateTime>,
    /// Its messages that aren't deleted, as of when it was read. Updates
    /// don't keep it current.
    pub message_count: u32,
    /// Its latest message, as of when it was read. Updates don't keep it
    /// current.
    pub latest_message: Option<MessagePosition>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl ServerThread {
    pub fn to_ref(&self) -> ServerThreadRef {
        ServerThreadRef::new(self.host.clone(), self.id)
    }

    pub fn server_ref(&self) -> ServerRef {
        ServerRef::new(self.host.clone(), self.server_id)
    }

    pub fn text_channel_ref(&self) -> TextChannelRef {
        TextChannelRef::new(self.host.clone(), self.text_channel_id)
    }

    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// The title to show: its own, or the first line of the starter message
    /// with text.
    pub fn display_title(&self) -> String {
        if let Some(title) = &self.title {
            return title.clone();
        }
        let line = self
            .starter_preview
            .as_ref()
            .and_then(|preview| preview.content.body())
            .and_then(|body| {
                body.lines().map(str::trim).find(|line| !line.is_empty())
            });
        match line {
            Some(line) => {
                let mut title = line
                    .chars()
                    .take(UNTITLED_THREAD_TITLE_LENGTH)
                    .collect::<String>();
                if line.chars().count() > UNTITLED_THREAD_TITLE_LENGTH {
                    title.push('…');
                }
                title
            }
            None => "Untitled thread".into(),
        }
    }
}

impl fmt::Display for ServerThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_title())
    }
}

/// A new thread beneath a parent server channel, started by the requesting
/// user. Each kind of parent decides which fields it needs: threads in text
/// channels need a starter message in the parent's text channel, which can
/// start only one thread.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServerThread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// The thread's first message, sent along with it by its creator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<NewMessage>,
}

/// A thread that was just created, with its first message if it was sent
/// along with it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreatedServerThread {
    pub thread: ServerThread,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<Message>,
}

/// Changes to a thread, with optimistic concurrency. Omitted fields are
/// unchanged, and an explicit null clears the title or metadata.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerThreadUpdate {
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<Option<Metadata>>,
    /// Archives or reopens the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::MessageContent;

    fn thread(title: Option<&str>, starter: Option<&str>) -> ServerThread {
        ServerThread {
            id: ServerThreadId::new(),
            host: Host::parse("localhost").unwrap(),
            server_id: ServerId::new(),
            parent_channel_id: ServerChannelId::new(),
            text_channel_id: TextChannelId::new(),
            starter_message_id: Some(MessageId::new()),
            starter_preview: starter.map(|body| MessageReplyPreview {
                author: None,
                content: MessageContent::Active {
                    body: body.into(),
                    deleted_at: (),
                },
            }),
            title: title.map(Into::into),
            creator: None,
            metadata: None,
            archived_at: None,
            message_count: 0,
            latest_message: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn untitled_threads_show_the_start_of_their_starter_message() {
        assert_eq!(thread(Some("Plans"), Some("hi")).display_title(), "Plans");
        assert_eq!(
            thread(None, Some("  first line \nsecond")).display_title(),
            "first line"
        );
        assert_eq!(thread(None, Some("\n  \nhello")).display_title(), "hello");
        let long = "a".repeat(UNTITLED_THREAD_TITLE_LENGTH + 1);
        assert_eq!(
            thread(None, Some(&long)).display_title(),
            format!("{}…", &long[..UNTITLED_THREAD_TITLE_LENGTH])
        );
        assert_eq!(thread(None, None).display_title(), "Untitled thread");
    }
}
