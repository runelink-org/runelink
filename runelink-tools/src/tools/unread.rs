use std::collections::HashMap;

use futures_util::{StreamExt, stream, try_join};
use runelink_client::requests;
use runelink_types::{
    DmChannel, MessagePosition, MessageRef, ReadPositionSummary,
    ServerChannelKind, ServerChannelRef, ServerRef, ServerThreadRef,
    TextChannelRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    MAX_CONCURRENT_REQUESTS,
    dms::{Dm, fetch_dm_channels},
};
use crate::{Effect, Result, Session, Tool, text::Text};

/// List the text channels, forums, threads, and DMs with messages you haven't
/// read. Read them with `read_messages`, after `last_read_message_ref` if there
/// is one, except for `also_read_message_refs`. A forum's messages are its new
/// posts, whose replies are in the threads that `get_thread` gives. An
/// `unread_count` of 100 means at least 100.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListUnread {}

#[derive(Serialize)]
pub struct Unread {
    #[serde(flatten)]
    place: Place,
    unread_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_read_message_ref: Option<Text<MessageRef>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    also_read_message_refs: Vec<Text<MessageRef>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Place {
    Dm(Dm),
    Server {
        text_channel_ref: Text<TextChannelRef>,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_title: Option<String>,
        channel_title: String,
        channel_ref: Text<ServerChannelRef>,
        channel_kind: ServerChannelKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        thread_title: Option<String>,
    },
}

impl Tool for ListUnread {
    const NAME: &'static str = "list_unread";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<Unread>;

    async fn run(self, session: &Session) -> Result<Vec<Unread>> {
        let Session {
            client,
            api_url,
            access_token,
            user_ref,
            ..
        } = session;
        let (positions, servers, dms) = try_join!(
            requests::read_positions::fetch_all(client, api_url, access_token),
            requests::memberships::fetch_by_user(
                client,
                api_url,
                access_token,
                user_ref.clone(),
            ),
            fetch_dm_channels(session),
        )?;
        let servers = servers
            .into_iter()
            .map(|membership| {
                (membership.server.to_ref(), membership.server.title)
            })
            .collect();
        let dms = dms
            .into_iter()
            .map(|dm_channel| (dm_channel.text_channel_ref(), dm_channel))
            .collect();
        let positions = positions
            .into_iter()
            .filter(|position| position.unread_count > 0);
        let unread = stream::iter(positions)
            .map(|position| describe(session, &servers, &dms, position))
            .buffered(MAX_CONCURRENT_REQUESTS)
            .filter_map(std::future::ready)
            .collect()
            .await;
        Ok(unread)
    }
}

/// Say where the unread messages are, unless that was just deleted, or the user
/// left or can't reach it.
async fn describe(
    session: &Session,
    servers: &HashMap<ServerRef, String>,
    dms: &HashMap<TextChannelRef, DmChannel>,
    position: ReadPositionSummary,
) -> Option<Unread> {
    let Session {
        client,
        api_url,
        access_token,
        ..
    } = session;
    let text_channel_ref = position.text_channel_ref;
    let host = &text_channel_ref.host;
    let place = if let Some(channel_id) = position.channel_id {
        let channel_ref = ServerChannelRef::new(host.clone(), channel_id);
        let channel = requests::channels::fetch_by_id(
            client,
            api_url,
            access_token,
            &channel_ref,
        )
        .await
        .ok()?;
        let thread_title = match position.thread_id {
            Some(thread_id) => {
                let thread_ref = ServerThreadRef::new(host.clone(), thread_id);
                let thread = requests::threads::fetch_by_id(
                    client,
                    api_url,
                    access_token,
                    &thread_ref,
                )
                .await
                .ok()?;
                Some(thread.display_title())
            }
            None => None,
        };
        Place::Server {
            server_title: servers.get(&channel.server_ref()).cloned(),
            text_channel_ref: Text(text_channel_ref.clone()),
            channel_ref: Text(channel_ref),
            channel_kind: channel.kind(),
            channel_title: channel.title,
            thread_title,
        }
    } else {
        let dm_channel = dms.get(&text_channel_ref)?.clone();
        Place::Dm(Dm::fetch(session, dm_channel).await)
    };
    let message_ref = |message: MessagePosition| {
        Text(MessageRef::new(host.clone(), message.id))
    };
    Some(Unread {
        place,
        unread_count: position.unread_count,
        last_read_message_ref: position.read_message.map(message_ref),
        also_read_message_refs: position
            .read_marks
            .into_iter()
            .map(message_ref)
            .collect(),
    })
}
