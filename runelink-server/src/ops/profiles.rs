use std::time::Duration;

use runelink_types::{
    channel::{TextChannelOwner, TextChannelOwnerRef},
    profile::{FullProfile, NewProfile, ProfileRef, ProfileUpdate},
    ws::{FederationWsReply, FederationWsRequest},
};
use time::OffsetDateTime;

use super::federation;
use crate::{
    auth::Session, config::Locality, error::ApiResult, queries, state::AppState,
};

/// Create a message profile.
pub async fn create(
    state: &AppState,
    session: &Session,
    owner_ref: &TextChannelOwnerRef,
    new_profile: &NewProfile,
) -> ApiResult<FullProfile> {
    match state.config.locality(&owner_ref.host) {
        Locality::Local => {
            queries::profiles::insert(
                &*state.db_pool,
                owner_ref.id,
                new_profile,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ProfilesCreate {
                owner: owner_ref.id,
                new_profile: new_profile.clone(),
            },
            FederationWsReply::ProfilesCreate(profile) => profile
        ),
    }
}

/// Get a server profile or message profile.
pub async fn get_by_ref(
    state: &AppState,
    session: &Session,
    profile_ref: &ProfileRef,
) -> ApiResult<FullProfile> {
    match state.config.locality(&profile_ref.host) {
        Locality::Local => {
            let (_, profile) =
                queries::profiles::get_by_id(&*state.db_pool, profile_ref.id)
                    .await?;
            Ok(profile)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ProfilesGetById {
                profile_id: profile_ref.id,
            },
            FederationWsReply::ProfilesGetById(profile) => profile
        ),
    }
}

/// Change a message profile.
pub async fn update(
    state: &AppState,
    session: &Session,
    profile_ref: &ProfileRef,
    profile_update: ProfileUpdate,
) -> ApiResult<FullProfile> {
    match state.config.locality(&profile_ref.host) {
        Locality::Local => {
            let (owner, _) =
                queries::profiles::get_by_id(&*state.db_pool, profile_ref.id)
                    .await?;
            state
                .actors
                .update_profile(
                    owner,
                    profile_ref.id,
                    profile_update,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ProfilesUpdate {
                profile_id: profile_ref.id,
                profile_update,
            },
            FederationWsReply::ProfilesUpdate(profile) => profile
        ),
    }
}

/// How long a message profile stays without a message that links to it.
const UNUSED_LIFETIME: time::Duration = time::Duration::hours(1);

const CLEANUP_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Delete unused message profiles from time to time.
pub async fn run_cleanup(state: AppState) {
    loop {
        let changed_before = OffsetDateTime::now_utc() - UNUSED_LIFETIME;
        if let Err(error) =
            queries::profiles::delete_unused(&*state.db_pool, changed_before)
                .await
        {
            log::warn!("Failed to delete unused profiles: {error}");
        }
        tokio::time::sleep(CLEANUP_INTERVAL).await;
    }
}

/// Auth requirements for profile operations.
pub mod auth {
    use runelink_types::{
        dm_channel::DmChannelRef, host::Host, server::ServerRef,
    };

    use super::*;
    use crate::{auth::Requirement as Req, ops::messages::auth::owner_reader};

    /// Admins choose what messages show in place of their authors.
    fn owner_admin(host: &Host, owner: TextChannelOwner) -> Req {
        match owner {
            TextChannelOwner::Server(server_id) => {
                Req::ServerAdmin(ServerRef::new(host.clone(), server_id))
            }
            TextChannelOwner::DmChannel(dm_channel_id) => Req::DmChannelAdmin(
                DmChannelRef::new(host.clone(), dm_channel_id),
            ),
        }
    }

    pub fn create(state: &AppState, owner_ref: &TextChannelOwnerRef) -> Req {
        if state.config.locality(&owner_ref.host).is_remote() {
            return Req::Client;
        }
        owner_admin(&owner_ref.host, owner_ref.id).client_only()
    }

    pub async fn get_by_ref(
        state: &AppState,
        profile_ref: &ProfileRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&profile_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let owner = owner(state, profile_ref).await?;
        Ok(owner_reader(&profile_ref.host, owner).client_only())
    }

    pub async fn update(
        state: &AppState,
        profile_ref: &ProfileRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&profile_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let owner = owner(state, profile_ref).await?;
        Ok(owner_admin(&profile_ref.host, owner).client_only())
    }

    async fn owner(
        state: &AppState,
        profile_ref: &ProfileRef,
    ) -> ApiResult<TextChannelOwner> {
        let (owner, _) =
            queries::profiles::get_by_id(&*state.db_pool, profile_ref.id)
                .await?;
        Ok(owner)
    }

    pub mod federated {
        use super::*;

        pub fn create(owner_ref: &TextChannelOwnerRef) -> Req {
            owner_admin(&owner_ref.host, owner_ref.id).federated_only()
        }

        pub async fn get_by_ref(
            state: &AppState,
            profile_ref: &ProfileRef,
        ) -> ApiResult<Req> {
            let owner = owner(state, profile_ref).await?;
            Ok(owner_reader(&profile_ref.host, owner).federated_only())
        }

        pub async fn update(
            state: &AppState,
            profile_ref: &ProfileRef,
        ) -> ApiResult<Req> {
            let owner = owner(state, profile_ref).await?;
            Ok(owner_admin(&profile_ref.host, owner).federated_only())
        }
    }
}
