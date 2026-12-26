use runelink_types::{User, UserRef};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    Error, Result, Session, Tool, ToolDefinition, define, run, text::Text,
};

mod channels;
mod documents;
mod messages;
mod servers;
mod threads;
mod unread;

/// How many requests one tool call makes at a time.
const MAX_CONCURRENT_REQUESTS: usize = 8;

#[derive(Serialize)]
pub struct UserView {
    pub user_ref: Text<UserRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

impl From<User> for UserView {
    fn from(user: User) -> Self {
        Self {
            user_ref: Text(user.as_ref()),
            display_name: user.display_name,
        }
    }
}

macro_rules! tools {
    ($($tool:ty),+ $(,)?) => {
        /// Every tool.
        pub fn definitions() -> Vec<ToolDefinition> {
            vec![$(define::<$tool>()),+]
        }

        /// Call a tool by name, returning its result as JSON.
        pub async fn call(
            session: &Session,
            name: &str,
            arguments: Map<String, Value>,
        ) -> Result<String> {
            match name {
                $(<$tool as Tool>::NAME => {
                    run::<$tool>(session, arguments).await
                })+
                _ => Err(Error::UnknownTool(name.into())),
            }
        }
    };
}

tools![
    servers::GetMe,
    servers::ListServers,
    servers::FindServers,
    servers::JoinServer,
    servers::ListServerMembers,
    channels::ListChannels,
    channels::CreateChannel,
    channels::ListDms,
    channels::OpenDm,
    channels::CreateGroupDm,
    threads::ListThreads,
    threads::GetThread,
    threads::CreateThread,
    documents::ReadDocument,
    documents::UpdateDocument,
    unread::ListUnread,
    messages::ReadMessages,
    messages::MarkRead,
    messages::SendMessage,
    messages::EditMessage,
    messages::DeleteMessage,
];
