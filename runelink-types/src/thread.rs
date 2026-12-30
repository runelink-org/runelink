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
/// Threads start from a message in the parent's text channel, which stays
/// there. In a forum, threads are posts, whose starter message is sent along
/// with the thread.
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
    /// When the starter message was sent, which places it in the parent's
    /// text channel along with its ID.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub starter_created_at: Option<OffsetDateTime>,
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
    /// A new message in an archived thread reopens it.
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

/// A new thread beneath a parent server channel, started and joined by the
/// requesting user. Each kind of parent decides which fields it needs:
/// threads in text channels need a `starter_message_id` in the parent's text
/// channel, which can start only one thread, and posts in forums need a
/// `title` and a `starter_message`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServerThread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_message_id: Option<MessageId>,
    /// A starter message to send in the parent's text channel along with the
    /// thread, by its creator. Its idempotency key keeps retries from
    /// starting the thread twice. As with their other messages, it counts as
    /// read for its creator without a mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_message: Option<NewMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// The thread's first message, sent along with it by its creator. Only
    /// threads in text channels take one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<NewMessage>,
}

/// A thread that was just created, with the messages sent along with it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreatedServerThread {
    pub thread: ServerThread,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_message: Option<Message>,
}

/// What a page of threads is sorted by.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum ServerThreadSort {
    /// When its latest message was sent, or it was created, if it has none.
    #[default]
    LatestActivity,
    /// When it was created.
    Created,
}

/// Which way a page is sorted.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Newest first.
    #[default]
    Descending,
    Ascending,
}

/// Which page of the threads beneath a server channel to get, and how they
/// are sorted and filtered. Pages continue after the `next` cursor of the
/// page before them, with the same sorting and filters.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerThreadPageQuery {
    #[serde(default)]
    pub sort: ServerThreadSort,
    #[serde(default)]
    pub direction: SortDirection,
    /// Whether the requesting user's unread threads come before the others,
    /// each sorted the same way. As in [`ReadPositionSummary`], a thread is
    /// unread if its starter message is, or, if they are in it, its other
    /// messages, unless it is archived. One read between pages is listed again
    /// among the read ones.
    ///
    /// [`ReadPositionSummary`]: crate::read_position::ReadPositionSummary
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread_first: bool,
    /// Only archived threads, or only those that aren't. Without it, both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Only threads the requesting user is in, or only those they aren't.
    /// Without it, both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined: Option<bool>,
    /// Only threads with this text in their title, ignoring case. Blank text
    /// filters nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Only threads started by users with this text in their username or the
    /// name shown for them, ignoring case: that of the profile that the
    /// starter message links to, if it is theirs, or else their display name
    /// in the server. If it has an `@`, usernames are searched as `name@host`.
    /// Blank text filters nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// Whether `creator` is a whole display name, username, `@host`, or
    /// `name@host`, rather than part of one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub creator_exact: bool,
    /// The cursor to continue after, as a page's `next` gives it, which has
    /// both `after_time` and `after_id` or neither. Times are compared to the
    /// microsecond, so clients send `after_time` back unchanged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub after_time: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<ServerThreadId>,
    /// The cursor's `after_unread`, for pages with unread threads first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_unread: bool,
    /// At most this many threads, which must be at least 1. Without it, the
    /// channel's host picks a default, and it lowers limits above its
    /// maximum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl ServerThreadPageQuery {
    /// Where the page continues after, from both cursor fields, or `None`
    /// from neither. `after_unread` is part of one with unread threads first.
    pub fn cursor(
        &self,
    ) -> Result<Option<ServerThreadPageCursor>, &'static str> {
        if self.after_unread && !(self.unread_first && self.after_id.is_some())
        {
            return Err("A thread page cursor's after_unread needs \
                unread_first, after_time, and after_id");
        }
        match (self.after_time, self.after_id) {
            (Some(after_time), Some(after_id)) => {
                Ok(Some(ServerThreadPageCursor {
                    after_time,
                    after_id,
                    after_unread: self.after_unread,
                }))
            }
            (None, None) => Ok(None),
            _ => Err("A thread page cursor needs both after_time and after_id"),
        }
    }

    /// The query for the page after a cursor.
    pub fn after(&self, cursor: ServerThreadPageCursor) -> Self {
        Self {
            after_time: Some(cursor.after_time),
            after_id: Some(cursor.after_id),
            after_unread: cursor.after_unread,
            ..self.clone()
        }
    }
}

/// Where a page of threads ends: the sorted time and ID of its last thread,
/// and, with unread threads first, whether it was one of them.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerThreadPageCursor {
    #[serde(with = "time::serde::rfc3339")]
    pub after_time: OffsetDateTime,
    pub after_id: ServerThreadId,
    pub after_unread: bool,
}

/// A page of threads beneath a server channel.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerThreadPage {
    pub threads: Vec<ServerThread>,
    /// Where the next page starts, unless this is the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<ServerThreadPageCursor>,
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
            starter_created_at: None,
            starter_preview: starter.map(|body| MessageReplyPreview {
                author: None,
                profile: None,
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
    fn page_cursors_are_whole() {
        let page = ServerThreadPageQuery {
            unread_first: true,
            ..Default::default()
        };
        assert_eq!(page.cursor(), Ok(None));
        let cursor = ServerThreadPageCursor {
            after_time: OffsetDateTime::UNIX_EPOCH,
            after_id: ServerThreadId::new(),
            after_unread: true,
        };
        let next = page.after(cursor);
        assert_eq!(next.cursor(), Ok(Some(cursor)));
        for partial in [
            ServerThreadPageQuery {
                after_id: None,
                ..next.clone()
            },
            ServerThreadPageQuery {
                after_id: None,
                after_time: None,
                ..next.clone()
            },
            ServerThreadPageQuery {
                unread_first: false,
                ..next
            },
        ] {
            assert!(partial.cursor().is_err());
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
