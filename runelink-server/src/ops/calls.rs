//! Requests about calls, which the voice channel's host answers.

use jsonwebtoken::{Algorithm, Header};
use runelink_types::{
    call::{
        CallNegotiation, CallParticipantId, CallReply, CallRequest, CallSecret,
        HostCalls, JOIN_TOKEN_LIFETIME,
    },
    channel::{VoiceChannelId, VoiceChannelRef},
    host::Host,
    user::UserRef,
    ws::{FederationWsReply, FederationWsRequest},
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::federation;
use crate::{
    auth::Session,
    calls::Reservation,
    config::Locality,
    error::{ApiError, ApiResult},
    queries,
    sfu::JoinClaims,
    state::AppState,
};

/// Get the calls on a host in the servers that a user is in.
pub async fn get_all(
    state: &AppState,
    session: &Session,
    target_host: Option<&Host>,
) -> ApiResult<HostCalls> {
    if let Locality::Remote(host) = state.config.target_locality(target_host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::CallsGetAll,
            FederationWsReply::CallsGetAll(calls) => calls
        );
    }
    let host = state.config.public_host();
    let is_available = state.config.call_addrs.is_some();
    let server_ids = queries::memberships::get_local_server_ids_for_user(
        &*state.db_pool,
        session.require_user_ref()?,
    )
    .await?;
    let (revision, calls) = state.calls.get_by_servers(host, &server_ids);
    Ok(HostCalls {
        is_available,
        revision,
        calls,
    })
}

/// Handle a request about a voice channel's call. Only members of the channel's
/// server can join it, and what else they ask for is about the place that they
/// got by joining.
pub async fn handle(
    state: &AppState,
    session: &Session,
    voice_channel_ref: &VoiceChannelRef,
    call_request: CallRequest,
) -> ApiResult<CallReply> {
    if let Locality::Remote(host) =
        state.config.locality(&voice_channel_ref.host)
    {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::Calls {
                voice_channel_id: voice_channel_ref.id,
                call_request,
            },
            FederationWsReply::Calls(reply) => reply
        );
    }
    let voice_channel_id = voice_channel_ref.id;
    let user_ref = session.require_user_ref()?;
    let calls = &state.calls;
    match call_request {
        CallRequest::Join {
            participant_id,
            is_muted,
        } => {
            join(state, user_ref, voice_channel_id, participant_id, is_muted)
                .await
        }
        CallRequest::Negotiate(negotiation) => {
            let CallNegotiation { participant_id, .. } = negotiation;
            calls.check(voice_channel_id, participant_id, user_ref)?;
            let answer = state.sfu.negotiate(negotiation).await?;
            Ok(CallReply::Negotiated { answer })
        }
        CallRequest::SetMuted {
            participant_id,
            is_muted,
        } => {
            calls.set_muted(
                voice_channel_id,
                participant_id,
                user_ref,
                is_muted,
            )?;
            Ok(CallReply::MutedSet)
        }
        CallRequest::Leave { participant_id } => {
            calls.leave(participant_id, user_ref);
            Ok(CallReply::Left)
        }
    }
}

async fn join(
    state: &AppState,
    user_ref: &UserRef,
    voice_channel_id: VoiceChannelId,
    had_place: Option<CallParticipantId>,
    is_muted: bool,
) -> ApiResult<CallReply> {
    let find_location = || {
        queries::channels::find_voice_channel_for_member(
            &*state.db_pool,
            voice_channel_id,
            user_ref,
        )
    };
    let location = find_location().await?.ok_or(ApiError::NotFound)?;
    // Only for members, since a peer could make up any number of users
    state.calls.count_request(user_ref)?;
    let host = state.config.public_host();
    let reservation = state
        .calls
        .join(host, location, user_ref, had_place, is_muted)?;
    let participant_id = reservation.participant_id;
    // Access that was lost before the place was there didn't end it
    find_location()
        .await
        .and_then(|location| location.ok_or(ApiError::NotFound))
        .inspect_err(|_| state.calls.leave(participant_id, user_ref))?;
    Ok(CallReply::Joined {
        participant_id,
        join_token: join_token(state, user_ref, reservation)?,
        sfu_id: reservation.sfu_id,
        call: state.calls.get(host, voice_channel_id),
    })
}

fn join_token(
    state: &AppState,
    user_ref: &UserRef,
    reservation: Reservation,
) -> ApiResult<CallSecret> {
    let iat = OffsetDateTime::now_utc().unix_timestamp();
    let claims = JoinClaims {
        iss: state.config.public_host().to_string(),
        aud: reservation.sfu_id,
        sub: user_ref.to_string(),
        call_id: reservation.call_id,
        participant_id: reservation.participant_id,
        jti: Uuid::new_v4(),
        iat,
        exp: iat + JOIN_TOKEN_LIFETIME.as_secs() as i64,
    };
    jsonwebtoken::encode(
        &Header::new(Algorithm::EdDSA),
        &claims,
        &state.key_manager.private_key,
    )
    .map(CallSecret)
    .map_err(|error| {
        ApiError::Internal(format!("Failed to sign a join token: {error}"))
    })
}
