use runelink_client::ws::{Error, HostErrorKind};
use runelink_types::{
    ClientWsReply, ClientWsRequest, ClientWsUpdate, FullProfile,
    FullServerMembership, Host, Message, NewDmChannel, NewMessage, NewProfile,
    NewServerThread, ProfileId, ProfileRef, ProfileUpdate, ServerRef,
    TextChannelOwner, TextChannelRef,
};
use time::OffsetDateTime;

use crate::{host::TestHost, user::TestUser};

fn assert_kind<T: std::fmt::Debug>(
    result: Result<T, Error>,
    kind: HostErrorKind,
) {
    match result {
        Err(Error::Host(error)) if error.kind == kind => {}
        other => panic!("expected {kind:?}, got {other:?}"),
    }
}

impl TestUser {
    pub async fn create_profile(
        &self,
        host: &Host,
        owner: TextChannelOwner,
        display_name: &str,
    ) -> Result<FullProfile, Error> {
        let reply = self
            .request(ClientWsRequest::ProfilesCreate {
                host: host.clone(),
                owner,
                new_profile: NewProfile {
                    display_name: display_name.into(),
                    bio: Some("From another app".into()),
                },
            })
            .await?;
        let ClientWsReply::ProfilesCreate(profile) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(profile)
    }

    async fn update_profile(
        &self,
        profile_ref: &ProfileRef,
        display_name: &str,
    ) -> Result<FullProfile, Error> {
        let reply = self
            .request(ClientWsRequest::ProfilesUpdate {
                profile_ref: profile_ref.clone(),
                profile_update: ProfileUpdate {
                    display_name: Some(Some(display_name.into())),
                    bio: None,
                },
            })
            .await?;
        let ClientWsReply::ProfilesUpdate(profile) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(profile)
    }

    async fn update_server_profile(
        &self,
        server_ref: &ServerRef,
        profile_update: ProfileUpdate,
    ) -> FullServerMembership {
        request!(
            self,
            ClientWsRequest::MembershipsUpdateProfile {
                server_ref: server_ref.clone(),
                user_ref: self.user_ref.clone(),
                profile_update,
            },
            ClientWsReply::MembershipsUpdateProfile(membership) => membership
        )
    }

    fn message(
        &self,
        profile_id: Option<ProfileId>,
        displayed_created_at: Option<OffsetDateTime>,
    ) -> NewMessage {
        NewMessage {
            author: self.user_ref.clone(),
            body: "Hello".into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: None,
            profile_id,
            displayed_created_at,
        }
    }

    async fn send_as(
        &self,
        channel: &TextChannelRef,
        profile_id: Option<ProfileId>,
        displayed_created_at: Option<OffsetDateTime>,
    ) -> Result<Message, Error> {
        let reply = self
            .request(ClientWsRequest::MessagesCreate {
                text_channel_ref: channel.clone(),
                new_message: self.message(profile_id, displayed_created_at),
                mark_read: false,
            })
            .await?;
        let ClientWsReply::MessagesCreate(message) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(message)
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn server_profiles_reach_members_on_other_hosts() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let server_ref = alice.create_channel().await.server_ref();
    bob.join(server_ref.clone()).await;

    let membership = bob
        .update_server_profile(
            &server_ref,
            ProfileUpdate {
                display_name: Some(Some("Captain".into())),
                bio: Some(Some("Aye".into())),
            },
        )
        .await;
    let profile = membership.profile.expect("bob has a server profile");
    assert_eq!(profile.display_name.as_deref(), Some("Captain"));
    let seen = alice
        .next_update(|update| match update {
            ClientWsUpdate::MembershipUpserted(membership) => {
                membership.profile
            }
            _ => None,
        })
        .await;
    assert_eq!(seen, profile);
    let profile_ref = ProfileRef::new(server_ref.host.clone(), profile.id);
    let full = request!(
        alice,
        ClientWsRequest::ProfilesGetByRef { profile_ref: profile_ref.clone() },
        ClientWsReply::ProfilesGetByRef(profile) => profile
    );
    assert_eq!(full.bio.as_deref(), Some("Aye"));

    // It is the member's own, so an admin can't change it, nor have messages
    // show it.
    assert_kind(
        alice.update_profile(&profile_ref, "Swabbie").await,
        HostErrorKind::NotFound,
    );
    assert_kind(
        alice
            .request(ClientWsRequest::MembershipsUpdateProfile {
                server_ref: server_ref.clone(),
                user_ref: bob.user_ref.clone(),
                profile_update: ProfileUpdate::default(),
            })
            .await,
        HostErrorKind::Forbidden,
    );

    // Without its last field, nothing is left of it.
    let update = ProfileUpdate {
        display_name: Some(None),
        bio: None,
    };
    let membership = bob.update_server_profile(&server_ref, update).await;
    assert_eq!(membership.profile.unwrap().display_name, None);
    let update = ProfileUpdate {
        display_name: None,
        bio: Some(None),
    };
    let membership = bob.update_server_profile(&server_ref, update).await;
    assert_eq!(membership.profile, None);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn only_admins_send_messages_with_profiles() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    // The admin is on another host than the server
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let server_ref = channel.server_ref();
    let elsewhere = alice.create_channel().await.server_ref();
    bob.join(server_ref.clone()).await;

    let owner = TextChannelOwner::Server(server_ref.id);
    let dana = alice
        .create_profile(&server_ref.host, owner, "Dana")
        .await
        .unwrap();
    let dana_id = dana.profile.id;
    let dana_ref = ProfileRef::new(server_ref.host.clone(), dana_id);
    let sent_at = OffsetDateTime::from_unix_timestamp(1_577_934_245).unwrap();

    assert_kind(
        bob.create_profile(&server_ref.host, owner, "Eve").await,
        HostErrorKind::Forbidden,
    );
    assert_kind(
        bob.update_profile(&dana_ref, "Eve").await,
        HostErrorKind::Forbidden,
    );
    assert_kind(
        bob.send_as(&text_channel, Some(dana_id), None).await,
        HostErrorKind::Forbidden,
    );
    assert_kind(
        bob.send_as(&text_channel, None, Some(sent_at)).await,
        HostErrorKind::Forbidden,
    );

    // Nor along with a thread.
    let new_thread = NewServerThread {
        starter_message_id: None,
        starter_message: Some(bob.message(Some(dana_id), None)),
        title: None,
        metadata: None,
        first_message: None,
    };
    assert_kind(
        bob.request(ClientWsRequest::ThreadsCreate {
            channel_ref: channel.to_ref(),
            new_thread: Box::new(new_thread),
        })
        .await,
        HostErrorKind::Forbidden,
    );

    // Neither another server's profiles nor members' own can be linked to.
    let other = alice
        .create_profile(
            &elsewhere.host,
            TextChannelOwner::Server(elsewhere.id),
            "Other",
        )
        .await
        .unwrap();
    let own = bob
        .update_server_profile(
            &server_ref,
            ProfileUpdate {
                display_name: Some(Some("Captain".into())),
                bio: None,
            },
        )
        .await
        .profile
        .unwrap();
    for id in [other.profile.id, own.id] {
        assert_kind(
            alice.send_as(&text_channel, Some(id), None).await,
            HostErrorKind::BadRequest,
        );
    }

    let message = alice
        .send_as(&text_channel, Some(dana_id), Some(sent_at))
        .await
        .unwrap();
    assert_eq!(message.profile, Some(dana.profile));
    assert_eq!(message.displayed_created_at, Some(sent_at));
    assert_eq!(bob.next_message().await, message);

    // A change shows on the messages that were sent before it.
    let renamed = alice.update_profile(&dana_ref, "Dana B").await.unwrap();
    assert_eq!(renamed.bio, dana.bio);
    let seen = bob
        .next_update(|update| match update {
            ClientWsUpdate::ProfileUpserted(changed) => Some(changed.profile),
            _ => None,
        })
        .await;
    assert_eq!(seen, renamed.profile);
    let messages = bob.messages(&text_channel).await;
    assert_eq!(messages[0].profile, Some(renamed.profile));

    // Nothing of who it showed is left of a deleted message.
    let deleted = request!(
        alice,
        ClientWsRequest::MessagesDelete {
            message_ref: message.to_ref(),
        },
        ClientWsReply::MessagesDelete(message) => message
    );
    assert_eq!(deleted.profile, None);
    assert_eq!(deleted.displayed_created_at, None);

    // A server can be deleted along with profiles that its messages link to.
    alice
        .send_as(&text_channel, Some(dana_id), None)
        .await
        .unwrap();
    request!(
        alice,
        ClientWsRequest::ServersDelete { server_ref },
        ClientWsReply::ServersDelete => ()
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn group_dm_admins_send_messages_with_profiles() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&host, "bob").await;
    let create = async |new_dm_channel| {
        request!(
            alice,
            ClientWsRequest::DmChannelsCreate {
                new_dm_channel,
                target_host: None,
            },
            ClientWsReply::DmChannelsCreate(dm_channel) => dm_channel
        )
    };
    let group = create(NewDmChannel::Group {
        title: None,
        user_refs: vec![bob.user_ref.clone()],
    })
    .await;
    let owner = TextChannelOwner::DmChannel(group.id);
    let dana = alice
        .create_profile(&group.host, owner, "Dana")
        .await
        .unwrap();
    assert_kind(
        bob.create_profile(&group.host, owner, "Eve").await,
        HostErrorKind::Forbidden,
    );
    let message = alice
        .send_as(&group.text_channel_ref(), Some(dana.profile.id), None)
        .await
        .unwrap();
    assert_eq!(message.profile, Some(dana.profile.clone()));
    assert_eq!(bob.next_message().await, message);
    let dana_ref = ProfileRef::new(group.host.clone(), dana.profile.id);
    let renamed = alice.update_profile(&dana_ref, "Dana B").await.unwrap();
    assert_eq!(
        bob.messages(&group.text_channel_ref()).await[0].profile,
        Some(renamed.profile)
    );

    // Nobody is an admin of a one-to-one DM channel.
    let direct = create(NewDmChannel::OneToOne {
        user_ref: bob.user_ref.clone(),
    })
    .await;
    let owner = TextChannelOwner::DmChannel(direct.id);
    assert_kind(
        alice.create_profile(&direct.host, owner, "Dana").await,
        HostErrorKind::Forbidden,
    );
    let sent_at = OffsetDateTime::UNIX_EPOCH;
    assert_kind(
        alice
            .send_as(&direct.text_channel_ref(), None, Some(sent_at))
            .await,
        HostErrorKind::Forbidden,
    );
}
