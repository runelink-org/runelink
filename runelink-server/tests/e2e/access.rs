//! Hosts that only some users may use.

use runelink_client::{
    requests,
    ws::{Error, HostErrorKind},
};
use runelink_types::{
    AuthTokenRefreshRequest, ClientWsReply, ClientWsRequest, NewAsset,
    SignupRequest, UserRef,
};

use crate::{
    host::TestHost,
    user::{PASSWORD, TestUser, http_client},
};

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn limited_hosts_refuse_other_users() {
    let host = TestHost::start_limited(|host| {
        vec![UserRef::new("carol".into(), host.clone())]
    })
    .await;
    let carol = TestUser::sign_up(&host, "carol").await;
    let client = http_client();
    let api_url = host.host.api_url(false);

    let signup = SignupRequest {
        name: "mallory".into(),
        password: PASSWORD.into(),
    };
    let error = requests::auth::signup(&client, &api_url, &signup)
        .await
        .unwrap_err();
    assert!(is_unauthorized(&error), "{error:?}");
    let error = requests::users::fetch_by_ref(
        &client,
        &api_url,
        None,
        carol.user_ref.clone(),
    )
    .await
    .unwrap_err();
    assert!(is_unauthorized(&error), "{error:?}");
    let profile = requests::users::fetch_by_ref(
        &client,
        &api_url,
        Some(&carol.tokens().await.access_token),
        carol.user_ref.clone(),
    )
    .await
    .unwrap();
    assert_eq!(profile.user.as_ref(), carol.user_ref);

    let mallory = TestUser::connect(&host, "mallory");
    for request in [
        ClientWsRequest::AuthSignup(signup),
        ClientWsRequest::UsersGetByRef {
            user_ref: carol.user_ref.clone(),
        },
    ] {
        assert_refused(mallory.request(request).await);
    }
    assert_eq!(
        carol.look_up(&carol.user_ref).await.unwrap(),
        carol.user_ref
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn limited_hosts_refuse_other_hosts_users() {
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&peer, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let host = TestHost::start_limited(|host| {
        let carol = UserRef::new("carol".into(), host.clone());
        vec![alice.user_ref.clone(), carol]
    })
    .await;
    let carol = TestUser::sign_up(&host, "carol").await;
    let stranger_host = TestHost::start().await;
    let mallory = TestUser::sign_up(&stranger_host, "mallory").await;

    // Bob's home host may connect, but he may not use the host
    assert_refused(bob.create_dm(&carol.user_ref, &host.host).await);
    let joined = ClientWsRequest::ServersGetJoined {
        target_host: Some(host.host.clone()),
    };
    assert_refused(bob.request(joined).await);
    mallory.look_up(&carol.user_ref).await.unwrap_err();
    for dm_host in [&host.host, &stranger_host.host] {
        mallory
            .create_dm(&carol.user_ref, dm_host)
            .await
            .unwrap_err();
    }
    // His home host can ask about her for itself, as hosts that she joins do
    bob.look_up(&carol.user_ref).await.unwrap();
    // Nor may its users add him, as he would receive their messages
    carol
        .create_dm(&bob.user_ref, &host.host)
        .await
        .unwrap_err();
    let group = carol.create_group("Friends").await;
    carol.add_member(&group, &bob.user_ref).await.unwrap_err();
    carol.add_member(&group, &alice.user_ref).await.unwrap();
    // Nor does the host connect to others for its own users
    carol.look_up(&mallory.user_ref).await.unwrap_err();
    assert_eq!(carol.dm_channels().await.len(), 1);

    assert_eq!(
        alice.look_up(&carol.user_ref).await.unwrap(),
        carol.user_ref
    );
    alice.create_dm(&carol.user_ref, &host.host).await.unwrap();
    carol.create_dm(&alice.user_ref, &peer.host).await.unwrap();
    assert_eq!(carol.dm_channels().await.len(), 3);
    assert_eq!(alice.dm_channels().await.len(), 3);

    // Their own home host asks for them, over HTTP too
    let profile = requests::users::fetch_by_ref(
        &http_client(),
        &peer.host.api_url(false),
        Some(&alice.tokens().await.access_token),
        carol.user_ref.clone(),
    )
    .await
    .unwrap();
    assert_eq!(profile.user.as_ref(), carol.user_ref);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn users_who_are_no_longer_allowed_cannot_log_in() {
    let mut host = TestHost::start().await;
    let mallory = TestUser::sign_up(&host, "mallory").await;
    let tokens = mallory.tokens().await;
    let client = http_client();
    let api_url = host.host.api_url(false);
    let look_up = async |token: &str| {
        let user_ref = mallory.user_ref.clone();
        requests::users::fetch_by_ref(&client, &api_url, Some(token), user_ref)
            .await
    };
    // Other hosts don't even look at who asks
    look_up("expired").await.unwrap();
    let refresh = AuthTokenRefreshRequest {
        refresh_token: tokens.refresh_token,
        scope: None,
        client_id: None,
    };
    let mut database = host.connect_database().await;
    let mut count = async || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM sessions),
                (SELECT count(*) FROM refresh_tokens)",
        )
        .fetch_one(&mut database)
        .await
        .unwrap()
    };
    let before = count().await;
    host.restart_with(|config| {
        format!(
            "{config}allowed_users = [\"carol@{}\"]\n",
            mallory.user_ref.host
        )
    })
    .await;

    // Not even with what they are still logged in with
    let token = &tokens.access_token;
    let error = look_up(token).await.unwrap_err();
    assert!(is_unauthorized(&error), "{error:?}");
    let error = requests::assets::fetch_urls(
        &client,
        &api_url,
        token,
        &host.host,
        &[],
        false,
    )
    .await
    .unwrap_err();
    assert!(is_unauthorized(&error), "{error:?}");
    let mallory = TestUser::connect(&host, "mallory");
    assert_refused(mallory.log_in(PASSWORD).await);
    let request = ClientWsRequest::AuthTokenRefresh(refresh);
    assert_refused(mallory.request(request).await);
    // Neither started a session nor used up the token
    assert_eq!(count().await, before);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_who_are_no_longer_allowed_cannot_exchange_files() {
    let mut host = TestHost::start().await;
    let peer = TestHost::start().await;
    let carol = TestUser::sign_up(&host, "carol").await;
    let channel = carol.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let alice = TestUser::sign_up(&peer, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    for user in [&alice, &bob] {
        user.join(channel.server_ref()).await;
    }
    let asset_id = bob.upload(&text_channel, "file").await.id;
    let message = bob.send_attachments(&text_channel, vec![asset_id]).await;
    message.unwrap();
    host.restart_with(|config| {
        format!("{config}allowed_users = [\"{}\"]\n", alice.user_ref)
    })
    .await;

    alice.upload(&text_channel, "file").await;
    let urls = alice
        .asset_urls(&host.host, vec![asset_id], false)
        .await
        .unwrap();
    assert_eq!(urls.len(), 1);
    for request in [
        ClientWsRequest::AssetsGetUrls {
            host: host.host.clone(),
            asset_ids: vec![asset_id],
            download: false,
        },
        ClientWsRequest::AssetsCreate {
            text_channel_ref: text_channel.clone(),
            new_asset: NewAsset {
                name: "file.txt".into(),
                content_type: "text/plain".into(),
                size: 4,
            },
        },
    ] {
        assert_refused(bob.request(request).await);
    }
}

fn is_unauthorized(error: &runelink_client::Error) -> bool {
    matches!(error, runelink_client::Error::Status(status, _) if *status == 401)
}

fn assert_refused(result: Result<ClientWsReply, Error>) {
    assert!(
        matches!(&result, Err(Error::Host(error)) if error.kind == HostErrorKind::Auth),
        "{result:?}"
    );
}
