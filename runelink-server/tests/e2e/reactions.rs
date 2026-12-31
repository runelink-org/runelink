//! Reactions to messages.

use runelink_client::ws::{Error, HostErrorKind};
use runelink_types::{
    ClientWsReply, ClientWsRequest, ClientWsUpdate, Message, MessageReactions,
    MessageReactionsUpdate, MessageRef, ReactionChange, TextChannelRef,
    reaction::MAX_MESSAGE_EMOJI,
};

use crate::{host::TestHost, user::TestUser};

async fn set_reaction(
    user: &TestUser,
    message: &Message,
    emoji: &str,
    reacted: bool,
) -> Result<MessageReactions, Error> {
    let message_ref = message.to_ref();
    let emoji = emoji.into();
    let request = ClientWsRequest::ReactionsSet {
        message_ref,
        emoji,
        reacted,
    };
    match user.request(request).await? {
        ClientWsReply::ReactionsSet(reactions) => Ok(reactions),
        reply => panic!("unexpected reply: {reply:?}"),
    }
}

/// Waits for the next update about one message.
async fn next_change(
    user: &mut TestUser,
    channel: &TextChannelRef,
) -> MessageReactionsUpdate {
    let update = user
        .next_update(|update| match update {
            ClientWsUpdate::ReactionsUpdated(update) => Some(update),
            _ => None,
        })
        .await;
    assert_eq!(update.text_channel_ref, *channel);
    let [message] = <[_; 1]>::try_from(update.messages).unwrap();
    message
}

fn change(user: &TestUser, emoji: &str, reacted: bool) -> ReactionChange {
    ReactionChange {
        user_ref: user.user_ref.clone(),
        emoji: emoji.into(),
        reacted,
    }
}

fn counts(reactions: &MessageReactions) -> Vec<(&str, u32)> {
    let counts = reactions.counts.iter();
    counts.map(|c| (c.emoji.as_str(), c.count)).collect()
}

fn assert_refused(
    result: Result<MessageReactions, Error>,
    kind: HostErrorKind,
) {
    assert!(
        matches!(&result, Err(Error::Host(error)) if error.kind == kind),
        "{result:?}"
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_on_other_hosts_react_to_messages() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let outsider = TestUser::sign_up(&peer, "outsider").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    let message = alice.send(&text_channel, "hello").await;
    assert_eq!(message.reactions, None);

    let reactions = set_reaction(&bob, &message, "👍", true).await.unwrap();
    assert_eq!(counts(&reactions), [("👍", 1)]);
    assert_eq!(reactions.own, ["👍"]);
    for user in [&mut alice, &mut bob] {
        let update = next_change(user, &text_channel).await;
        assert_eq!(update.message_id, message.id);
        assert_eq!(update.reactions.counts, reactions.counts);
        assert_eq!(update.reactions.updated_at, reactions.updated_at);
        assert_eq!(update.reactions.own, [""; 0]);
    }

    // Doing so again changes nothing, and neither does another spelling
    let again = set_reaction(&bob, &message, "👍", true).await.unwrap();
    assert_eq!(again, reactions);
    set_reaction(&alice, &message, "👍", true).await.unwrap();
    set_reaction(&alice, &message, "❤", true).await.unwrap();
    let reactions = set_reaction(&alice, &message, "❤️", true).await.unwrap();
    assert_eq!(counts(&reactions), [("👍", 2), ("❤️", 1)]);

    // Everyone gets their own with messages, however they get them
    for (user, own) in [(&alice, vec!["👍", "❤️"]), (&bob, vec!["👍"])]
    {
        let [listed] =
            <[_; 1]>::try_from(user.messages(&text_channel).await).unwrap();
        let read = listed.reactions.as_ref().unwrap();
        assert_eq!(read.counts, reactions.counts);
        assert_eq!(read.own, own);
        let message_ref = message.to_ref();
        assert_eq!(get(user, message_ref).await, listed);
    }

    let error = HostErrorKind::Auth;
    assert_refused(set_reaction(&outsider, &message, "👍", true).await, error);
    for emoji in ["", "a", ":+1:", "👍👍"] {
        let result = set_reaction(&bob, &message, emoji, true).await;
        assert_refused(result, HostErrorKind::BadRequest);
    }

    let reactions = set_reaction(&bob, &message, "👍", false).await.unwrap();
    assert_eq!(counts(&reactions), [("👍", 1), ("❤️", 1)]);
    assert_eq!(reactions.own, [""; 0]);
    let removal = change(&bob, "👍", false);
    while !next_change(&mut alice, &text_channel)
        .await
        .changes
        .contains(&removal)
    {}

    // They don't count as edits, and go with the message
    let message_ref = message.to_ref();
    let read = get(&bob, message_ref.clone()).await;
    assert_eq!(read.updated_at, message.updated_at);
    request!(
        alice,
        ClientWsRequest::MessagesDelete {
            message_ref: message_ref.clone(),
        },
        ClientWsReply::MessagesDelete(_) => ()
    );
    assert_eq!(get(&bob, message_ref).await.reactions, None);
    let result = set_reaction(&bob, &message, "👍", true).await;
    assert_refused(result, HostErrorKind::Conflict);
}

async fn get(user: &TestUser, message_ref: MessageRef) -> Message {
    request!(
        user,
        ClientWsRequest::MessagesGetById {
            message_ref,
            allow_deferred_asset_urls: false,
        },
        ClientWsReply::MessagesGetById(message) => message.content
    )
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn reactions_in_quick_succession_are_sent_together() {
    let host = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let message = alice.send(&text_channel, "hello").await;

    let emoji: Vec<_> = ('🍇'..).take(MAX_MESSAGE_EMOJI as usize + 1).collect();
    let (last, emoji) = emoji.split_last().unwrap();
    for emoji in emoji {
        set_reaction(&alice, &message, &emoji.to_string(), true)
            .await
            .unwrap();
    }
    let mut changes = Vec::new();
    let mut updates = 0;
    while changes.len() < emoji.len() {
        let update = next_change(&mut alice, &text_channel).await;
        changes.extend(update.changes);
        updates += 1;
    }
    let expected: Vec<_> = emoji
        .iter()
        .map(|emoji| change(&alice, &emoji.to_string(), true))
        .collect();
    assert_eq!(changes, expected);
    assert!(updates < emoji.len(), "{updates} updates");

    // A message has at most this many different ones
    let result = set_reaction(&alice, &message, &last.to_string(), true).await;
    assert_refused(result, HostErrorKind::Conflict);
    let first = emoji[0].to_string();
    set_reaction(&alice, &message, &first, false).await.unwrap();
    set_reaction(&alice, &message, &last.to_string(), true)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn reactions_stay_until_their_account_is_deleted() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&host, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    let message = alice.send(&text_channel, "hello").await;
    let reactions = set_reaction(&bob, &message, "👍", true).await.unwrap();

    let user_ref = bob.user_ref.clone();
    request!(
        bob,
        ClientWsRequest::MembershipsDelete {
            server_ref: channel.server_ref(),
            user_ref: user_ref.clone(),
        },
        ClientWsReply::MembershipsDelete => ()
    );
    let after = get(&alice, message.to_ref()).await.reactions.unwrap();
    assert_eq!(after.counts, reactions.counts);

    request!(
        bob,
        ClientWsRequest::UsersDelete { user_ref },
        ClientWsReply::UsersDelete => ()
    );
    let after = get(&alice, message.to_ref()).await.reactions.unwrap();
    assert_eq!(counts(&after), []);
}
