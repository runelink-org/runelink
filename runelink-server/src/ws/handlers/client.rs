use std::collections::HashSet;

use log::debug;
use runelink_types::{
    asset::WithAssetUrls,
    auth::{JwksResponse, OidcDiscoveryDocument},
    channel::TextChannelOwnerRef,
    presence::MAX_TYPING_CHANNELS,
    ws::{
        AuthTokenAccessRequest, ClientWsConnectionState, ClientWsReply,
        ClientWsRequest,
    },
};

use super::shared::{authorize_client, require_login};
use crate::{
    auth::Requirement,
    auth_service,
    bearer_auth::ClientAuth,
    error::{ApiError, ApiResult},
    ids::ConnId,
    ops,
    state::AppState,
};

/// Whether anyone may make a request, without logging in.
fn is_public(request: &ClientWsRequest) -> bool {
    matches!(
        request,
        ClientWsRequest::Ping
            | ClientWsRequest::OidcDiscovery
            | ClientWsRequest::OidcJwks
            | ClientWsRequest::ConnectionState
            | ClientWsRequest::AuthSignup(_)
            | ClientWsRequest::AuthTokenPassword(_)
            | ClientWsRequest::AuthTokenRefresh(_)
            | ClientWsRequest::AuthTokenAccess(_)
            | ClientWsRequest::AuthUserinfo
            | ClientWsRequest::AuthRegisterClient
            | ClientWsRequest::UsersGetByRef { .. }
            | ClientWsRequest::ServersGetAll { .. }
    )
}

/// Handle a client websocket request.
pub(super) async fn handle_client_request(
    state: &AppState,
    conn_id: ConnId,
    request: ClientWsRequest,
) -> ApiResult<ClientWsReply> {
    debug!("WS client: request={:#?}", request);
    // Before looking up what a request is about, as over HTTP
    if !is_public(&request) {
        require_login(state, conn_id).await?;
    }
    match request {
        ClientWsRequest::Ping => Ok(ClientWsReply::Pong),

        ClientWsRequest::OidcDiscovery => {
            let issuer = state.config.api_url();
            Ok(ClientWsReply::OidcDiscovery(OidcDiscoveryDocument {
                issuer: issuer.clone(),
                jwks_uri: format!("{issuer}/.well-known/jwks.json"),
                token_endpoint: format!("{issuer}/auth/token"),
                userinfo_endpoint: format!("{issuer}/auth/userinfo"),
                grant_types_supported: vec![
                    "password".into(),
                    "refresh_token".into(),
                ],
                response_types_supported: vec![],
                scopes_supported: vec![],
                token_endpoint_auth_methods_supported: vec!["none".into()],
            }))
        }

        ClientWsRequest::OidcJwks => {
            Ok(ClientWsReply::OidcJwks(JwksResponse {
                keys: vec![state.key_manager.public_jwk.clone()],
            }))
        }

        ClientWsRequest::ConnectionState => {
            let state =
                match state.client_ws_manager.authenticated(conn_id).await {
                    Some(ClientAuth { user_ref, .. }) => {
                        ClientWsConnectionState::Authenticated { user_ref }
                    }
                    None => ClientWsConnectionState::Unauthenticated,
                };
            Ok(ClientWsReply::ConnectionState(state))
        }

        ClientWsRequest::AuthTokenAccess(AuthTokenAccessRequest {
            access_token,
        }) => {
            let auth =
                auth_service::authenticate_access_token(state, &access_token)
                    .await?;
            let user_ref = auth.user_ref.clone();
            auth_service::authenticate_connection(state, conn_id, auth).await?;
            Ok(ClientWsReply::AuthTokenAccess(
                ClientWsConnectionState::Authenticated { user_ref },
            ))
        }

        ClientWsRequest::AuthSignup(signup_request) => {
            let user = auth_service::signup(state, signup_request).await?;
            Ok(ClientWsReply::AuthSignup(user))
        }

        ClientWsRequest::AuthTokenPassword(password_request) => {
            let issued =
                auth_service::issue_password_token(state, password_request)
                    .await?;
            auth_service::authenticate_connection(state, conn_id, issued.auth)
                .await?;
            Ok(ClientWsReply::AuthToken(issued.response))
        }

        ClientWsRequest::AuthTokenRefresh(refresh_request) => {
            let issued =
                auth_service::issue_refresh_token(state, refresh_request)
                    .await?;
            auth_service::authenticate_connection(state, conn_id, issued.auth)
                .await?;
            Ok(ClientWsReply::AuthToken(issued.response))
        }

        ClientWsRequest::AuthUserinfo | ClientWsRequest::AuthRegisterClient => {
            Err(ApiError::BadRequest(
                "This auth operation is not implemented over websocket".into(),
            ))
        }

        ClientWsRequest::LoginsGetAll => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let logins = ops::logins::get_all(state, &session).await?;
            Ok(ClientWsReply::LoginsGetAll(logins))
        }

        ClientWsRequest::LoginsCreateApiToken(new_token) => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let created =
                ops::logins::create_api_token(state, &session, new_token)
                    .await?;
            Ok(ClientWsReply::LoginsCreateApiToken(created))
        }

        ClientWsRequest::LoginsUpdateApiToken {
            login_id,
            api_token_update,
        } => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let login = ops::logins::update_api_token(
                state,
                &session,
                login_id,
                api_token_update,
            )
            .await?;
            Ok(ClientWsReply::LoginsUpdateApiToken(login))
        }

        ClientWsRequest::LoginsCreatePassword(new_password) => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let login =
                ops::logins::create_password(state, &session, new_password)
                    .await?;
            Ok(ClientWsReply::LoginsCreatePassword(login))
        }

        ClientWsRequest::LoginsDelete { login_id } => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            ops::logins::delete(state, &session, login_id, Some(conn_id))
                .await?;
            Ok(ClientWsReply::LoginsDelete)
        }

        ClientWsRequest::LoginSessionsGetAll => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let sessions = ops::logins::get_sessions(state, &session).await?;
            Ok(ClientWsReply::LoginSessionsGetAll(sessions))
        }

        ClientWsRequest::LoginSessionsDelete { session_id } => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            ops::logins::delete_session(
                state,
                &session,
                session_id,
                Some(conn_id),
            )
            .await?;
            Ok(ClientWsReply::LoginSessionsDelete)
        }

        ClientWsRequest::LinkedAccountsGetAll => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let users =
                ops::logins::get_linked_accounts(state, &session).await?;
            Ok(ClientWsReply::LinkedAccountsGetAll(users))
        }

        ClientWsRequest::LinkedAccountsCreate(new_account) => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let user = ops::logins::create_linked_account(
                state,
                &session,
                new_account,
            )
            .await?;
            Ok(ClientWsReply::LinkedAccountsCreate(user))
        }

        ClientWsRequest::LinkedAccountsLogIn(login) => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let tokens =
                ops::logins::log_in_linked_account(state, &session, login)
                    .await?;
            Ok(ClientWsReply::LinkedAccountsLogIn(tokens))
        }

        ClientWsRequest::AppsPreviewAuthorization(request) => {
            authorize_client(state, conn_id, ops::logins::auth::manage())
                .await?;
            let preview =
                ops::apps::preview_authorization(state, request).await?;
            Ok(ClientWsReply::AppsPreviewAuthorization(preview))
        }

        ClientWsRequest::AppsAuthorize(new_authorization) => {
            let session =
                authorize_client(state, conn_id, ops::logins::auth::manage())
                    .await?;
            let authorization =
                ops::apps::authorize(state, &session, new_authorization)
                    .await?;
            Ok(ClientWsReply::AppsAuthorize(authorization))
        }

        ClientWsRequest::UsersCreate(new_user) => {
            let session =
                authorize_client(state, conn_id, ops::users::auth::create())
                    .await?;
            let user = ops::users::create(state, &session, new_user).await?;
            Ok(ClientWsReply::UsersCreate(user))
        }

        ClientWsRequest::UsersGetAll => {
            authorize_client(state, conn_id, ops::users::auth::get_all())
                .await?;
            let users = ops::users::get_all(state).await?;
            Ok(ClientWsReply::UsersGetAll(users))
        }

        ClientWsRequest::UsersGetByRef { user_ref } => {
            let profile = ops::users::get_profile(state, user_ref).await?;
            Ok(ClientWsReply::UsersGetByRef(profile))
        }

        ClientWsRequest::UsersUpdate {
            user_ref,
            user_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::users::auth::update(user_ref.clone()),
            )
            .await?;
            let user =
                ops::users::update(state, &session, user_ref, user_update)
                    .await?;
            Ok(ClientWsReply::UsersUpdate(user))
        }

        ClientWsRequest::UsersDelete { user_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::users::auth::delete(user_ref.clone()),
            )
            .await?;
            ops::users::delete_home_user(state, &session, &user_ref).await?;
            Ok(ClientWsReply::UsersDelete)
        }

        ClientWsRequest::MembershipsGetByUser { user_ref } => {
            authorize_client(
                state,
                conn_id,
                ops::memberships::auth::get_by_user(user_ref.clone()),
            )
            .await?;
            let memberships =
                ops::memberships::get_by_user(state, user_ref).await?;
            Ok(ClientWsReply::MembershipsGetByUser(memberships))
        }

        ClientWsRequest::MembershipsGetMembersByServer { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::look_up(state, &server_ref).await?,
            )
            .await?;
            let members = ops::memberships::get_members_by_server(
                state,
                &session,
                &server_ref,
            )
            .await?;
            Ok(ClientWsReply::MembershipsGetMembersByServer(members))
        }

        ClientWsRequest::MembershipsGetByUserAndServer {
            server_ref,
            user_ref,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::look_up(state, &server_ref).await?,
            )
            .await?;
            let member = ops::memberships::get_member_by_user_and_server(
                state,
                &session,
                &server_ref,
                user_ref,
            )
            .await?;
            Ok(ClientWsReply::MembershipsGetByUserAndServer(member))
        }

        ClientWsRequest::MembershipsCreate { new_membership } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::memberships::auth::create(&new_membership),
            )
            .await?;
            let membership = ops::memberships::create(
                state,
                &session,
                &new_membership,
                None,
            )
            .await?;
            Ok(ClientWsReply::MembershipsCreate(membership))
        }

        ClientWsRequest::MembershipsUpdate {
            server_ref,
            user_ref,
            membership_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::memberships::auth::update(server_ref.clone()),
            )
            .await?;
            let membership = ops::memberships::update(
                state,
                &session,
                &server_ref,
                user_ref,
                membership_update,
            )
            .await?;
            Ok(ClientWsReply::MembershipsUpdate(membership))
        }

        ClientWsRequest::MembershipsUpdateProfile {
            server_ref,
            user_ref,
            profile_update,
        } => {
            let requirement = ops::memberships::auth::update_profile(
                server_ref.clone(),
                user_ref.clone(),
            );
            let session = authorize_client(state, conn_id, requirement).await?;
            let membership = ops::memberships::update_profile(
                state,
                &session,
                &server_ref,
                user_ref,
                profile_update,
            )
            .await?;
            Ok(ClientWsReply::MembershipsUpdateProfile(membership))
        }

        ClientWsRequest::MembershipsDelete {
            server_ref,
            user_ref,
        } => {
            let mut session = authorize_client(
                state,
                conn_id,
                ops::memberships::auth::delete(&server_ref, user_ref.clone()),
            )
            .await?;
            ops::memberships::delete(
                state,
                &mut session,
                &server_ref,
                user_ref,
            )
            .await?;
            Ok(ClientWsReply::MembershipsDelete)
        }

        ClientWsRequest::DmChannelsCreate {
            new_dm_channel,
            target_host,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::create(),
            )
            .await?;
            let dm_channel = ops::dm_channels::create(
                state,
                &session,
                &new_dm_channel,
                target_host.as_ref(),
            )
            .await?;
            Ok(ClientWsReply::DmChannelsCreate(dm_channel))
        }

        ClientWsRequest::DmChannelsGetById { dm_channel_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::get_by_id(dm_channel_ref.clone()),
            )
            .await?;
            let dm_channel =
                ops::dm_channels::get_by_id(state, &session, &dm_channel_ref)
                    .await?;
            Ok(ClientWsReply::DmChannelsGetById(dm_channel))
        }

        ClientWsRequest::DmChannelsUpdate {
            dm_channel_ref,
            dm_channel_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::update(dm_channel_ref.clone()),
            )
            .await?;
            let dm_channel = ops::dm_channels::update(
                state,
                &session,
                &dm_channel_ref,
                &dm_channel_update,
            )
            .await?;
            Ok(ClientWsReply::DmChannelsUpdate(dm_channel))
        }

        ClientWsRequest::DmMembershipsGetByUser { user_ref } => {
            authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::get_by_user(user_ref.clone()),
            )
            .await?;
            let memberships =
                ops::dm_channels::get_by_user(state, &user_ref).await?;
            Ok(ClientWsReply::DmMembershipsGetByUser(memberships))
        }

        ClientWsRequest::DmMembershipsGetMembersByDmChannel {
            dm_channel_ref,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::get_members(dm_channel_ref.clone()),
            )
            .await?;
            let members =
                ops::dm_channels::get_members(state, &session, &dm_channel_ref)
                    .await?;
            Ok(ClientWsReply::DmMembershipsGetMembersByDmChannel(members))
        }

        ClientWsRequest::DmMembershipsCreate { new_membership } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::create_membership(&new_membership),
            )
            .await?;
            let membership = ops::dm_channels::create_membership(
                state,
                &session,
                &new_membership,
            )
            .await?;
            Ok(ClientWsReply::DmMembershipsCreate(membership))
        }

        ClientWsRequest::DmMembershipsUpdate {
            dm_channel_ref,
            user_ref,
            membership_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::update_membership(
                    dm_channel_ref.clone(),
                ),
            )
            .await?;
            let membership = ops::dm_channels::update_membership(
                state,
                &session,
                &dm_channel_ref,
                user_ref,
                membership_update,
            )
            .await?;
            Ok(ClientWsReply::DmMembershipsUpdate(membership))
        }

        ClientWsRequest::DmMembershipsDelete {
            dm_channel_ref,
            user_ref,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::dm_channels::auth::delete(
                    dm_channel_ref.clone(),
                    user_ref.clone(),
                ),
            )
            .await?;
            ops::dm_channels::delete_membership(
                state,
                &session,
                &dm_channel_ref,
                &user_ref,
            )
            .await?;
            Ok(ClientWsReply::DmMembershipsDelete)
        }

        ClientWsRequest::ServersCreate {
            new_server,
            target_host,
        } => {
            let session =
                authorize_client(state, conn_id, ops::servers::auth::create())
                    .await?;
            let server = ops::servers::create(
                state,
                &session,
                &new_server,
                target_host.as_ref(),
            )
            .await?;
            Ok(ClientWsReply::ServersCreate(server))
        }

        ClientWsRequest::InvitesCreate {
            server_ref,
            new_invite,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value =
                ops::invites::create(state, &session, &server_ref, new_invite)
                    .await?;
            Ok(ClientWsReply::InvitesCreate(value))
        }

        ClientWsRequest::InvitesGetByServer {
            server_ref,
            include_spent,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value = ops::invites::get_by_server(
                state,
                &session,
                &server_ref,
                include_spent,
            )
            .await?;
            Ok(ClientWsReply::InvitesGetByServer(value))
        }

        ClientWsRequest::InvitesUpdate {
            server_ref,
            invite_code,
            invite_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value = ops::invites::update(
                state,
                &session,
                &server_ref,
                invite_code,
                invite_update,
            )
            .await?;
            Ok(ClientWsReply::InvitesUpdate(value))
        }

        ClientWsRequest::InvitesRevoke {
            server_ref,
            invite_code,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value =
                ops::invites::revoke(state, &session, &server_ref, invite_code)
                    .await?;
            Ok(ClientWsReply::InvitesRevoke(value))
        }

        ClientWsRequest::BansCreate { server_ref, target } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value =
                ops::bans::create(state, &session, &server_ref, target).await?;
            Ok(ClientWsReply::BansCreate(value))
        }

        ClientWsRequest::BansGetByServer { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let value =
                ops::bans::get_by_server(state, &session, &server_ref).await?;
            Ok(ClientWsReply::BansGetByServer(value))
        }

        ClientWsRequest::BansDelete { server_ref, target } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            ops::bans::delete(state, &session, &server_ref, target).await?;
            Ok(ClientWsReply::BansDelete)
        }

        ClientWsRequest::ServersGetPreview {
            server_ref,
            invite_code,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::get_preview(),
            )
            .await?;
            let server = ops::servers::get_preview(
                state,
                &session,
                &server_ref,
                invite_code.as_deref(),
            )
            .await?;
            Ok(ClientWsReply::ServersGetPreview(server))
        }

        ClientWsRequest::ServersGetAll { target_host } => {
            // Anyone may list them, but only users have invites
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::get_preview(),
            )
            .await
            .ok();
            let servers = ops::servers::get_all(
                state,
                session.as_ref(),
                target_host.as_ref(),
            )
            .await?;
            Ok(ClientWsReply::ServersGetAll(servers))
        }

        ClientWsRequest::ServersGetById { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::look_up(state, &server_ref).await?,
            )
            .await?;
            let server =
                ops::servers::get_by_id(state, &session, &server_ref).await?;
            Ok(ClientWsReply::ServersGetById(server))
        }

        ClientWsRequest::ServersGetWithChannels { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::get_with_channels(&server_ref),
            )
            .await?;
            let server_with_channels =
                ops::servers::get_with_channels(state, &session, &server_ref)
                    .await?;
            Ok(ClientWsReply::ServersGetWithChannels(server_with_channels))
        }

        ClientWsRequest::ServersGetJoined { target_host } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::get_joined(),
            )
            .await?;
            let servers =
                ops::servers::get_joined(state, &session, target_host.as_ref())
                    .await?;
            Ok(ClientWsReply::ServersGetJoined(servers))
        }

        ClientWsRequest::ServersUpdate {
            server_ref,
            server_update,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::manage(&server_ref),
            )
            .await?;
            let resource = ops::servers::update(
                state,
                &session,
                &server_ref,
                &server_update,
            )
            .await?;
            Ok(ClientWsReply::ServersUpdate(resource))
        }

        ClientWsRequest::ServersDelete { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::delete(&server_ref),
            )
            .await?;
            ops::servers::delete(state, &session, &server_ref).await?;
            Ok(ClientWsReply::ServersDelete)
        }

        ClientWsRequest::ServersMove {
            server_ref,
            server_move,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::servers::auth::move_server(),
            )
            .await?;
            let server_refs = ops::servers::move_server(
                state,
                &session,
                server_ref,
                server_move,
            )
            .await?;
            Ok(ClientWsReply::ServersMove(server_refs))
        }

        ClientWsRequest::ChannelsCreate {
            server_ref,
            new_channel,
        } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::channels::auth::create(&server_ref),
            )
            .await?;
            let channel = ops::channels::create(
                state,
                &session,
                &server_ref,
                &new_channel,
            )
            .await?;
            Ok(ClientWsReply::ChannelsCreate(channel))
        }

        ClientWsRequest::ChannelsGetAll { target_host } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::channels::auth::get_all(),
            )
            .await?;
            let channels =
                ops::channels::get_all(state, &session, target_host.as_ref())
                    .await?;
            Ok(ClientWsReply::ChannelsGetAll(channels))
        }

        ClientWsRequest::ChannelsGetByServer { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::channels::auth::get_by_server(&server_ref),
            )
            .await?;
            let channels =
                ops::channels::get_by_server(state, &session, &server_ref)
                    .await?;
            Ok(ClientWsReply::ChannelsGetByServer(channels))
        }

        ClientWsRequest::ChannelsGetById { channel_ref } => {
            let requirement =
                ops::channels::auth::get_by_id(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let channel =
                ops::channels::get_by_id(state, &session, &channel_ref).await?;
            Ok(ClientWsReply::ChannelsGetById(channel))
        }

        ClientWsRequest::ChannelsUpdate {
            channel_ref,
            channel_update,
        } => {
            let requirement =
                ops::channels::auth::update(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let resource = ops::channels::update(
                state,
                &session,
                &channel_ref,
                &channel_update,
            )
            .await?;
            Ok(ClientWsReply::ChannelsUpdate(resource))
        }

        ClientWsRequest::ChannelsGetDocument { channel_ref } => {
            let requirement =
                ops::channels::auth::get_by_id(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let document =
                ops::channels::get_document(state, &session, &channel_ref)
                    .await?;
            Ok(ClientWsReply::ChannelsGetDocument(document))
        }

        ClientWsRequest::ChannelsUpdateDocument {
            channel_ref,
            document_update,
        } => {
            let requirement =
                ops::channels::auth::update(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let document = ops::channels::update_document(
                state,
                &session,
                &channel_ref,
                &document_update,
            )
            .await?;
            Ok(ClientWsReply::ChannelsUpdateDocument(document))
        }

        ClientWsRequest::ChannelsDelete { channel_ref } => {
            let requirement =
                ops::channels::auth::delete(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            ops::channels::delete(state, &session, &channel_ref).await?;
            Ok(ClientWsReply::ChannelsDelete)
        }

        ClientWsRequest::ChannelsMove {
            channel_ref,
            channel_move,
        } => {
            let requirement =
                ops::channels::auth::move_channel(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let channels = ops::channels::move_channel(
                state,
                &session,
                &channel_ref,
                &channel_move,
            )
            .await?;
            Ok(ClientWsReply::ChannelsMove(channels))
        }

        ClientWsRequest::ProfilesCreate {
            host,
            owner,
            new_profile,
        } => {
            let owner_ref = TextChannelOwnerRef::new(host, owner);
            let requirement = ops::profiles::auth::create(state, &owner_ref);
            let session = authorize_client(state, conn_id, requirement).await?;
            let profile = ops::profiles::create(
                state,
                &session,
                &owner_ref,
                &new_profile,
            )
            .await?;
            Ok(ClientWsReply::ProfilesCreate(profile))
        }

        ClientWsRequest::ProfilesGetByRef { profile_ref } => {
            let requirement =
                ops::profiles::auth::get_by_ref(state, &profile_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let profile =
                ops::profiles::get_by_ref(state, &session, &profile_ref)
                    .await?;
            Ok(ClientWsReply::ProfilesGetByRef(profile))
        }

        ClientWsRequest::ProfilesUpdate {
            profile_ref,
            profile_update,
        } => {
            let requirement =
                ops::profiles::auth::update(state, &profile_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let profile = ops::profiles::update(
                state,
                &session,
                &profile_ref,
                profile_update,
            )
            .await?;
            Ok(ClientWsReply::ProfilesUpdate(profile))
        }

        ClientWsRequest::AssetsCreate {
            text_channel_ref,
            new_asset,
        } => {
            let requirement =
                ops::assets::auth::create(state, &text_channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let upload = ops::assets::create(
                state,
                &session,
                &text_channel_ref,
                &new_asset,
            )
            .await?;
            Ok(ClientWsReply::AssetsCreate(upload))
        }

        ClientWsRequest::AssetsComplete { asset_ref } => {
            let requirement =
                ops::assets::auth::manage(state, &asset_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let asset =
                ops::assets::complete(state, &session, &asset_ref).await?;
            Ok(ClientWsReply::AssetsComplete(asset))
        }

        ClientWsRequest::AssetsDelete { asset_ref } => {
            let requirement =
                ops::assets::auth::manage(state, &asset_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            ops::assets::delete(state, &session, &asset_ref).await?;
            Ok(ClientWsReply::AssetsDelete)
        }

        ClientWsRequest::AssetsGetUrls {
            host,
            asset_ids,
            download,
        } => {
            let requirement = ops::assets::auth::get_urls();
            let session = authorize_client(state, conn_id, requirement).await?;
            let urls = ops::assets::get_urls(
                state, &session, &host, &asset_ids, download,
            )
            .await?;
            Ok(ClientWsReply::AssetsGetUrls(urls))
        }

        ClientWsRequest::AssetsGetUserLimits { user_ref } => {
            let requirement = ops::assets::auth::limits();
            authorize_client(state, conn_id, requirement).await?;
            let limits = ops::assets::get_user_limits(state, &user_ref).await?;
            Ok(ClientWsReply::AssetsGetUserLimits(limits))
        }

        ClientWsRequest::AssetsUpdateUserLimits {
            user_ref,
            limits_update,
        } => {
            let requirement = ops::assets::auth::limits();
            authorize_client(state, conn_id, requirement).await?;
            let limits = ops::assets::update_user_limits(
                state,
                &user_ref,
                &limits_update,
            )
            .await?;
            Ok(ClientWsReply::AssetsUpdateUserLimits(limits))
        }

        ClientWsRequest::AssetsGetStoreLimits { text_channel_ref } => {
            let requirement = ops::assets::auth::limits();
            authorize_client(state, conn_id, requirement).await?;
            let limits =
                ops::assets::get_store_limits(state, &text_channel_ref).await?;
            Ok(ClientWsReply::AssetsGetStoreLimits(limits))
        }

        ClientWsRequest::AssetsUpdateStoreLimits {
            text_channel_ref,
            limits_update,
        } => {
            let requirement = ops::assets::auth::limits();
            authorize_client(state, conn_id, requirement).await?;
            let limits = ops::assets::update_store_limits(
                state,
                &text_channel_ref,
                &limits_update,
            )
            .await?;
            Ok(ClientWsReply::AssetsUpdateStoreLimits(limits))
        }

        ClientWsRequest::MessagesCreate {
            text_channel_ref,
            new_message,
            mark_read,
        } => {
            let requirement = ops::messages::auth::create(
                state,
                &text_channel_ref,
                &new_message.author,
            );
            let session = authorize_client(state, conn_id, requirement).await?;
            let message = ops::messages::create(
                state,
                &session,
                &text_channel_ref,
                &new_message,
            )
            .await?;
            ops::read_positions::mark_sent(
                state,
                &session,
                &text_channel_ref,
                &message,
                mark_read,
            )
            .await;
            Ok(ClientWsReply::MessagesCreate(message))
        }

        ClientWsRequest::MessagesGetByTextChannel {
            text_channel_ref,
            page,
            allow_deferred_asset_urls,
        } => {
            let requirement = ops::messages::auth::get_by_text_channel(
                state,
                &text_channel_ref,
            )
            .await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let messages = ops::messages::get_by_text_channel(
                state,
                &session,
                &text_channel_ref,
                page,
            )
            .await?;
            let urls = ops::assets::urls_of_messages(
                state,
                &session,
                &text_channel_ref.host,
                &messages.messages,
                allow_deferred_asset_urls.then_some(conn_id),
            )
            .await;
            Ok(ClientWsReply::MessagesGetByTextChannel(WithAssetUrls {
                content: messages,
                urls,
            }))
        }

        ClientWsRequest::MessagesGetById {
            message_ref,
            allow_deferred_asset_urls,
        } => {
            let requirement =
                ops::messages::auth::get_by_id(state, &message_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let message =
                ops::messages::get_by_id(state, &session, &message_ref).await?;
            let urls = ops::assets::urls_of_messages(
                state,
                &session,
                &message_ref.host,
                std::slice::from_ref(&message),
                allow_deferred_asset_urls.then_some(conn_id),
            )
            .await;
            Ok(ClientWsReply::MessagesGetById(WithAssetUrls {
                content: message,
                urls,
            }))
        }

        ClientWsRequest::MessagesUpdate {
            message_ref,
            message_update,
        } => {
            let target = ops::messages::locate(state, &message_ref).await?;
            let session = authorize_client(
                state,
                conn_id,
                ops::messages::auth::update(&target),
            )
            .await?;
            let resource =
                ops::messages::update(state, &session, &message_update, target)
                    .await?;
            Ok(ClientWsReply::MessagesUpdate(resource))
        }

        ClientWsRequest::MessagesDelete { message_ref } => {
            let target = ops::messages::locate(state, &message_ref).await?;
            let session = authorize_client(
                state,
                conn_id,
                ops::messages::auth::delete(&target),
            )
            .await?;
            let message =
                ops::messages::delete(state, &session, target).await?;
            Ok(ClientWsReply::MessagesDelete(message))
        }

        ClientWsRequest::ReactionsSet {
            message_ref,
            emoji,
            reacted,
        } => {
            let target = ops::messages::locate(state, &message_ref).await?;
            let requirement = ops::reactions::auth::set(&target);
            let session = authorize_client(state, conn_id, requirement).await?;
            let reactions =
                ops::reactions::set(state, &session, target, emoji, reacted)
                    .await?;
            Ok(ClientWsReply::ReactionsSet(reactions))
        }

        ClientWsRequest::ReactionsGetUsers {
            message_ref,
            emoji,
            page,
        } => {
            let requirement =
                ops::messages::auth::get_by_id(state, &message_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let users = ops::reactions::get_users(
                state,
                &session,
                &message_ref,
                emoji,
                page,
            )
            .await?;
            Ok(ClientWsReply::ReactionsGetUsers(users))
        }

        ClientWsRequest::ReadPositionsGetAll => {
            let session = authorize_client(
                state,
                conn_id,
                ops::read_positions::auth::get(),
            )
            .await?;
            let summaries =
                ops::read_positions::get_all(state, &session).await?;
            Ok(ClientWsReply::ReadPositionsGetAll(summaries))
        }

        ClientWsRequest::ReadPositionsGetByTextChannel { text_channel_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::read_positions::auth::get(),
            )
            .await?;
            let summary = ops::read_positions::get_by_text_channel(
                state,
                &session,
                &text_channel_ref,
            )
            .await?;
            Ok(ClientWsReply::ReadPositionsGetByTextChannel(summary))
        }

        ClientWsRequest::ReadPositionsSet { message_ref } => {
            let requirement =
                ops::read_positions::auth::set(state, &message_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let position =
                ops::read_positions::set(state, &session, &message_ref).await?;
            Ok(ClientWsReply::ReadPositionsSet(position))
        }

        ClientWsRequest::ReadPositionsMark { message_ref } => {
            let requirement =
                ops::read_positions::auth::set(state, &message_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let position =
                ops::read_positions::mark(state, &session, &message_ref)
                    .await?;
            Ok(ClientWsReply::ReadPositionsMark(position))
        }

        ClientWsRequest::ThreadsCreate {
            channel_ref,
            new_thread,
        } => {
            let requirement =
                ops::threads::auth::create(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let created = ops::threads::create(
                state,
                &session,
                &channel_ref,
                &new_thread,
            )
            .await?;
            Ok(ClientWsReply::ThreadsCreate(Box::new(created)))
        }

        ClientWsRequest::ThreadsGetByServer { server_ref } => {
            let session = authorize_client(
                state,
                conn_id,
                ops::threads::auth::get_by_server(&server_ref),
            )
            .await?;
            let threads =
                ops::threads::get_by_server(state, &session, &server_ref)
                    .await?;
            Ok(ClientWsReply::ThreadsGetByServer(threads))
        }

        ClientWsRequest::ThreadsGetByChannel { channel_ref, page } => {
            let requirement =
                ops::channels::auth::get_by_id(state, &channel_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let page = ops::threads::get_by_channel(
                state,
                &session,
                &channel_ref,
                &page,
                None,
            )
            .await?;
            Ok(ClientWsReply::ThreadsGetByChannel(page))
        }

        ClientWsRequest::ThreadsGetById { thread_ref } => {
            let requirement =
                ops::threads::auth::get_by_id(state, &thread_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let thread =
                ops::threads::get_by_id(state, &session, &thread_ref).await?;
            Ok(ClientWsReply::ThreadsGetById(thread))
        }

        ClientWsRequest::ThreadsUpdate {
            thread_ref,
            thread_update,
        } => {
            let requirement =
                ops::threads::auth::update(state, &thread_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            let thread = ops::threads::update(
                state,
                &session,
                &thread_ref,
                &thread_update,
            )
            .await?;
            Ok(ClientWsReply::ThreadsUpdate(thread))
        }

        ClientWsRequest::ThreadsDelete { thread_ref } => {
            let requirement =
                ops::threads::auth::delete(state, &thread_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            ops::threads::delete(state, &session, &thread_ref).await?;
            Ok(ClientWsReply::ThreadsDelete)
        }

        ClientWsRequest::ThreadsJoin { thread_ref } => {
            let requirement =
                ops::threads::auth::join(state, &thread_ref).await?;
            let session = authorize_client(state, conn_id, requirement).await?;
            ops::threads::join(state, &session, &thread_ref).await?;
            Ok(ClientWsReply::ThreadsJoin)
        }

        ClientWsRequest::ThreadsLeave { thread_ref } => {
            let session =
                authorize_client(state, conn_id, ops::threads::auth::leave())
                    .await?;
            ops::threads::leave(state, &session, &thread_ref).await?;
            Ok(ClientWsReply::ThreadsLeave)
        }

        ClientWsRequest::PresenceStatusUpdate { status } => {
            let session =
                authorize_client(state, conn_id, Requirement::Client).await?;
            let user_ref = session.user_ref.ok_or_else(|| {
                ApiError::Forbidden("Only users have presence statuses".into())
            })?;
            state.presence.choose(user_ref, status);
            Ok(ClientWsReply::PresenceStatusUpdate)
        }

        ClientWsRequest::PresenceTypingUpdate { text_channel_refs } => {
            let session =
                authorize_client(state, conn_id, Requirement::Client).await?;
            let user_ref = session.user_ref.ok_or_else(|| {
                ApiError::Forbidden("Only users can be typing".into())
            })?;
            let unique = text_channel_refs.iter().collect::<HashSet<_>>();
            if unique.len() > MAX_TYPING_CHANNELS {
                return Err(ApiError::BadRequest(format!(
                    "Users can be typing in at most {MAX_TYPING_CHANNELS} channels"
                )));
            }
            state
                .presence
                .typing_updated(conn_id, user_ref, text_channel_refs);
            Ok(ClientWsReply::PresenceTypingUpdate)
        }
    }
}
