use runelink_types::{User, UserRef, metadata::Metadata};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    Content, Error, Result, Session, Tool, ToolDefinition, define, run,
    text::Text,
};

mod attachments;
mod bans;
mod channels;
mod dms;
mod documents;
mod invites;
mod linked_accounts;
mod logins;
mod members;
mod messages;
mod profiles;
mod servers;
mod threads;
mod unread;
mod users;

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

/// The output of tools that have nothing to return.
#[derive(Serialize)]
pub struct Done {
    done: bool,
}

fn is_empty(metadata: &Option<Metadata>) -> bool {
    metadata.as_ref().is_none_or(Metadata::is_empty)
}

/// An edit of text that can be removed, which models do by emptying it.
fn text_patch(text: Option<String>) -> Option<Option<String>> {
    text.map(|text| (!text.is_empty()).then_some(text))
}

/// An edit of metadata, which works like that of text.
fn metadata_patch(metadata: Option<Metadata>) -> Option<Option<Metadata>> {
    metadata.map(|metadata| (!metadata.is_empty()).then_some(metadata))
}

macro_rules! tools {
    ($($tool:ty),+ $(,)?) => {
        /// Every tool.
        pub fn definitions() -> Vec<ToolDefinition> {
            vec![$(define::<$tool>()),+]
        }

        /// Call a tool by name.
        pub async fn call(
            session: &Session,
            name: &str,
            arguments: Map<String, Value>,
        ) -> Result<Vec<Content>> {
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
    users::GetUser,
    users::ListUsers,
    users::UpdateUser,
    users::CreateUser,
    users::DeleteUser,
    servers::ListServers,
    servers::FindServers,
    servers::GetServer,
    servers::CreateServer,
    servers::UpdateServer,
    servers::DeleteServer,
    servers::JoinServer,
    servers::MoveServer,
    members::ListServerMembers,
    members::AddServerMember,
    members::SetServerMemberRole,
    members::RemoveServerMember,
    profiles::UpdateServerProfile,
    profiles::CreateMessageProfile,
    profiles::GetProfile,
    profiles::UpdateMessageProfile,
    invites::ListInvites,
    invites::CreateInvite,
    invites::UpdateInvite,
    invites::RevokeInvite,
    bans::ListServerBans,
    bans::BanFromServer,
    bans::UnbanFromServer,
    channels::ListChannels,
    channels::GetChannel,
    channels::CreateChannel,
    channels::UpdateChannel,
    channels::MoveChannel,
    channels::DeleteChannel,
    dms::ListDms,
    dms::OpenDm,
    dms::CreateGroupDm,
    dms::UpdateGroupDm,
    dms::AddDmMember,
    dms::SetDmMemberRole,
    dms::RemoveDmMember,
    threads::ListThreads,
    threads::ListJoinedThreads,
    threads::GetThread,
    threads::CreateThread,
    threads::UpdateThread,
    threads::DeleteThread,
    threads::JoinThread,
    threads::LeaveThread,
    documents::ReadDocument,
    documents::UpdateDocument,
    unread::ListUnread,
    messages::ReadMessages,
    messages::GetMessage,
    messages::MarkRead,
    messages::SendMessage,
    messages::EditMessage,
    messages::DeleteMessage,
    messages::AddReaction,
    messages::RemoveReaction,
    messages::ListReactionUsers,
    attachments::UploadAttachment,
    attachments::FinishUpload,
    attachments::ReadAttachment,
    logins::ListLogins,
    logins::CreatePassword,
    logins::CreateApiToken,
    logins::UpdateApiToken,
    logins::DeleteLogin,
    logins::EndSession,
    logins::SignUp,
    logins::LogIn,
    logins::RefreshTokens,
    logins::PreviewApp,
    logins::AuthorizeApp,
    linked_accounts::ListLinkedAccounts,
    linked_accounts::CreateLinkedAccount,
];

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn errors_name_the_argument() {
        let wrong = json!({
            "server_ref": "00000000-0000-0000-0000-000000000000@example.com",
            "include_spent": "yes",
        });
        let wrong = wrong.as_object().expect("an object").clone();
        let error = crate::parse::<invites::ListInvites>(wrong)
            .err()
            .expect("not a boolean");
        assert!(error.to_string().contains("include_spent"), "{error}");
    }
}
