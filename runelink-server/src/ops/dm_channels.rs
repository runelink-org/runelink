//! DM channels and their memberships.
//!
//! A DM channel's owning host asks every remote member's home host to cache
//! the DM channel and their memberships before it stores them itself, so that
//! a DM channel is never announced, or reported created, before every host
//! involved has it. If that or storing them fails, and they are surely not
//! stored, the hosts it asked are told to forget them, with the ordinary update
//! for a deletion. Home hosts hide cached memberships from their users until
//! the owning host announces them.
//!
//! Only the home host of one of its users may own a one-to-one DM channel, so
//! that no other host can make one up between them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use futures_util::future::join_all;
use runelink_types::{
    channel::TextChannelId,
    dm_channel::{
        DmChannel, DmChannelContent, DmChannelId, DmChannelKind,
        DmChannelMember, DmChannelMembership, DmChannelMembershipUpdate,
        DmChannelRef, DmChannelRole, DmChannelUpdate, FullDmChannelMembership,
        NewDmChannel, NewDmChannelMembership,
    },
    host::Host,
    user::{User, UserRef},
    ws::{
        ClientWsUpdate, FederationWsReply, FederationWsRequest,
        FederationWsUpdate,
    },
};

use super::{federation, users};
use crate::{
    auth::{Session, check_allowed},
    config::{HostConfig, Locality},
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Create a DM channel between the session's user and others, on `target_host`
/// (this host by default).
pub async fn create(
    state: &AppState,
    session: &Session,
    new_dm_channel: &NewDmChannel,
    target_host: Option<&Host>,
) -> ApiResult<DmChannel> {
    if let Locality::Remote(host) = state.config.target_locality(target_host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmChannelsCreate(new_dm_channel.clone()),
            FederationWsReply::DmChannelsCreate(dm_channel) => dm_channel
        );
    }
    let creator = session.user_ref.clone().ok_or_else(|| {
        ApiError::AuthError("DM channels are created for a user".into())
    })?;
    let (content, members) = members(&state.config, creator, new_dm_channel)?;
    let now = crate::db::now();
    let dm_channel = DmChannel {
        id: DmChannelId::new(),
        host: state.config.public_host().clone(),
        content,
        text_channel_id: TextChannelId::new(),
        created_at: now,
        updated_at: now,
    };
    check_one_to_one_host(&dm_channel)?;

    // Every member must exist, and remote members' records are stored along
    // with the DM channel.
    let users = futures_util::future::try_join_all(
        members
            .iter()
            .map(|(user_ref, _)| users::get_by_ref(state, user_ref.clone())),
    )
    .await?;
    let remote_users = users
        .into_iter()
        .filter(|user| state.config.locality(&user.host).is_remote())
        .collect::<Vec<User>>();

    let memberships = members
        .iter()
        .map(|(user_ref, role)| DmChannelMembership {
            dm_channel: dm_channel.clone(),
            user_ref: user_ref.clone(),
            role: *role,
            joined_at: now,
            updated_at: now,
            synced_at: None,
        })
        .collect();
    let dm_channel_ref = dm_channel.to_ref();
    let (hosts, cached) = cache_on_home_hosts(state, memberships).await;
    let member_refs = members
        .iter()
        .map(|(user_ref, _)| user_ref.clone())
        .collect::<Vec<_>>();
    let created = match cached {
        Ok(()) => {
            state
                .actors
                .create_dm_channel(
                    dm_channel,
                    members,
                    remote_users,
                    session.authorization(),
                )
                .await
        }
        Err(error) => Err(error),
    };
    match created {
        Ok(dm_channel) => {
            for user_ref in member_refs {
                state.presence.joined(user_ref, dm_channel.to_ref().into());
            }
            Ok(dm_channel)
        }
        Err(error) => {
            // Only once sure it wasn't stored, as it may be when committing
            // errs.
            let absent = matches!(
                queries::dm_channels::get_by_id(
                    &*state.db_pool,
                    &dm_channel_ref.host,
                    dm_channel_ref.id,
                )
                .await,
                Err(ApiError::NotFound)
            );
            if absent {
                let forget =
                    FederationWsUpdate::DmChannelDeleted { dm_channel_ref };
                state
                    .federation_ws_manager
                    .send_update_to_hosts(&hosts, forget)
                    .await;
            }
            Err(error)
        }
    }
}

/// The new DM channel's content and its members with their roles, the
/// creator first.
fn members(
    config: &HostConfig,
    creator: UserRef,
    new_dm_channel: &NewDmChannel,
) -> ApiResult<(DmChannelContent, Vec<(UserRef, DmChannelRole)>)> {
    match new_dm_channel {
        NewDmChannel::OneToOne { user_ref } => {
            if *user_ref == creator {
                return Err(ApiError::BadRequest(
                    "A one-to-one DM channel needs another user".into(),
                ));
            }
            // Nothing to moderate, so neither member is an admin.
            Ok((
                DmChannelContent::OneToOne {
                    user_refs: [creator.clone(), user_ref.clone()],
                },
                vec![
                    (creator, DmChannelRole::Member),
                    (user_ref.clone(), DmChannelRole::Member),
                ],
            ))
        }
        NewDmChannel::Group { title, user_refs } => {
            let mut seen = HashSet::from([creator.clone()]);
            let mut members = vec![(creator, DmChannelRole::Admin)];
            for user_ref in user_refs {
                if seen.insert(user_ref.clone()) {
                    members.push((user_ref.clone(), DmChannelRole::Member));
                }
            }
            let max = config.max_group_dm_members;
            if members.len() > max {
                return Err(ApiError::BadRequest(format!(
                    "Group DM channels on this host have at most {max} members"
                )));
            }
            Ok((
                DmChannelContent::Group {
                    title: queries::dm_channels::normalize_title(
                        title.as_deref(),
                    )?,
                },
                members,
            ))
        }
    }
}

/// Have each remote member's home host cache their memberships, waiting for
/// every one to confirm. Returns the hosts asked, which the caller tells to
/// forget them if this or storing them fails.
async fn cache_on_home_hosts(
    state: &AppState,
    memberships: Vec<DmChannelMembership>,
) -> (BTreeSet<Host>, ApiResult<()>) {
    let mut by_host = BTreeMap::<Host, Vec<DmChannelMembership>>::new();
    for membership in memberships {
        if state.config.locality(&membership.user_ref.host).is_remote() {
            // Their home host would get the DM channel's messages
            if let Err(error) =
                check_allowed(&state.config, &membership.user_ref)
            {
                return (BTreeSet::new(), Err(error));
            }
            by_host
                .entry(membership.user_ref.host.clone())
                .or_default()
                .push(membership);
        }
    }
    let results =
        join_all(by_host.into_iter().map(|(host, memberships)| async move {
            let result = federation::request!(
                state,
                &host,
                None,
                FederationWsRequest::DmMembershipsCache(memberships),
                FederationWsReply::DmMembershipsCache => ()
            );
            (host, result)
        }))
        .await;
    let hosts = results
        .iter()
        .map(|(host, _)| host.clone())
        .collect::<BTreeSet<_>>();
    let failures = results
        .into_iter()
        .filter_map(|(host, result)| {
            result.err().map(|error| format!("{host}: {error}"))
        })
        .collect::<Vec<_>>();
    if !failures.is_empty() {
        let error = ApiError::Internal(format!(
            "Members' home hosts could not add the DM channel ({})",
            failures.join("; ")
        ));
        return (hosts, Err(error));
    }
    (hosts, Ok(()))
}

/// Cache memberships of local users in a DM channel on `sender`, which owns it,
/// before it announces them.
pub async fn cache(
    state: &AppState,
    sender: &Host,
    memberships: &[DmChannelMembership],
) -> ApiResult<()> {
    check_cache(&state.config, sender, memberships)?;
    // Home hosts may refuse DM channels for their users here later, such as
    // from blocked hosts. For now, all are accepted.
    store_cached(state, memberships, false).await?;
    Ok(())
}

/// What `sender` may ask this host to cache.
fn check_cache(
    config: &HostConfig,
    sender: &Host,
    memberships: &[DmChannelMembership],
) -> ApiResult<()> {
    for membership in memberships {
        if membership.dm_channel.host != *sender {
            return Err(ApiError::AuthError(format!(
                "{sender} cannot add DM channels on another host"
            )));
        }
        if config.locality(&membership.user_ref.host).is_remote() {
            return Err(ApiError::BadRequest(
                "Only this host's users' memberships are cached here".into(),
            ));
        }
    }
    Ok(())
}

/// Cache memberships of local users in remote DM channels, along with their
/// DM channels, as `announced` or not. Returns whether any membership is newly
/// announced.
pub async fn store_cached(
    state: &AppState,
    memberships: &[DmChannelMembership],
    announced: bool,
) -> ApiResult<bool> {
    for membership in memberships {
        check_one_to_one_membership(membership)?;
    }
    let mut tx = state.db_pool.begin().await?;
    let mut dm_channel_refs = HashSet::new();
    for membership in memberships {
        if dm_channel_refs.insert(membership.dm_channel.to_ref()) {
            queries::dm_channels::upsert_remote(
                &mut *tx,
                &membership.dm_channel,
            )
            .await?;
        }
    }
    let mut newly_announced = false;
    for membership in memberships {
        newly_announced |= queries::dm_channels::upsert_remote_membership(
            &mut *tx, membership, announced,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(newly_announced)
}

/// Remove a user of any host from a cached DM channel of another host, and tell
/// its local members.
pub async fn forget_remote(
    state: &AppState,
    dm_channel_ref: DmChannelRef,
    user_ref: UserRef,
) -> ApiResult<()> {
    // Collected first, so that a local user who left hears about it. A user
    // whose membership was never announced never saw it.
    let targets = queries::dm_channels::get_remote_members(
        &state.db_pool,
        &dm_channel_ref,
    )
    .await?;
    if state.config.locality(&user_ref.host).is_local() {
        let announced = queries::dm_channels::delete_remote_membership(
            &state.db_pool,
            &dm_channel_ref,
            &user_ref,
        )
        .await?;
        // A forgotten add that nobody here heard about.
        if announced == Some(false) {
            return Ok(());
        }
        state.presence.left_remote(dm_channel_ref.clone().into());
    }
    let _ = state
        .client_ws_manager
        .send_update_to_users(
            targets,
            ClientWsUpdate::DmMembershipDeleted {
                dm_channel_ref,
                user_ref,
            },
        )
        .await;
    Ok(())
}

/// Forget the announced memberships cached in `host`'s DM channels that aren't
/// among the `members` it listed, which ended without this host hearing.
pub async fn forget_unlisted(
    state: &AppState,
    host: &Host,
    members: &HashMap<DmChannelId, HashSet<String>>,
) -> ApiResult<()> {
    let cached =
        queries::dm_channels::get_remote_on(&*state.db_pool, host).await?;
    for (dm_channel_id, user_ref) in cached {
        let is_listed = members
            .get(&dm_channel_id)
            .is_some_and(|names| names.contains(&user_ref.name));
        if !is_listed {
            let dm_channel_ref = DmChannelRef::new(host.clone(), dm_channel_id);
            forget_remote(state, dm_channel_ref, user_ref).await?;
        }
    }
    Ok(())
}

pub async fn get_by_id(
    state: &AppState,
    session: &Session,
    dm_channel_ref: &DmChannelRef,
) -> ApiResult<DmChannel> {
    match state.config.locality(&dm_channel_ref.host) {
        Locality::Local => {
            queries::dm_channels::get_by_id(
                &*state.db_pool,
                &dm_channel_ref.host,
                dm_channel_ref.id,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmChannelsGetById {
                dm_channel_id: dm_channel_ref.id,
            },
            FederationWsReply::DmChannelsGetById(dm_channel) => dm_channel
        ),
    }
}

pub async fn update(
    state: &AppState,
    session: &Session,
    dm_channel_ref: &DmChannelRef,
    update: &DmChannelUpdate,
) -> ApiResult<DmChannel> {
    match state.config.locality(&dm_channel_ref.host) {
        Locality::Local => {
            state
                .actors
                .update_dm_channel(
                    dm_channel_ref.id,
                    update.clone(),
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmChannelsUpdate {
                dm_channel_id: dm_channel_ref.id,
                dm_channel_update: update.clone(),
            },
            FederationWsReply::DmChannelsUpdate(dm_channel) => dm_channel
        ),
    }
}

/// The DM channels a local user is in, on any host, latest message first.
pub async fn get_by_user(
    state: &AppState,
    user_ref: &UserRef,
) -> ApiResult<Vec<DmChannelMembership>> {
    if state.config.locality(&user_ref.host).is_remote() {
        return Err(ApiError::BadRequest(
            "Only a user's home host lists their DM channels".into(),
        ));
    }
    queries::dm_channels::get_by_user(
        &state.db_pool,
        state.config.public_host(),
        user_ref,
    )
    .await
}

pub async fn get_members(
    state: &AppState,
    session: &Session,
    dm_channel_ref: &DmChannelRef,
) -> ApiResult<Vec<DmChannelMember>> {
    match state.config.locality(&dm_channel_ref.host) {
        Locality::Local => {
            queries::dm_channels::get_members(
                &*state.db_pool,
                dm_channel_ref.id,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmMembershipsGetMembersByDmChannel {
                dm_channel_id: dm_channel_ref.id,
            },
            FederationWsReply::DmMembershipsGetMembersByDmChannel(members) => members
        ),
    }
}

/// Add a member to a group DM channel.
pub async fn create_membership(
    state: &AppState,
    session: &Session,
    new_membership: &NewDmChannelMembership,
) -> ApiResult<FullDmChannelMembership> {
    let dm_channel_ref = &new_membership.dm_channel_ref;
    let user_ref = &new_membership.user_ref;
    if let Locality::Remote(host) = state.config.locality(&dm_channel_ref.host)
    {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmMembershipsCreate {
                dm_channel_id: dm_channel_ref.id,
                user_ref: user_ref.clone(),
                role: new_membership.role,
            },
            FederationWsReply::DmMembershipsCreate(membership) => membership
        );
    }
    let dm_channel = queries::dm_channels::get_by_id(
        &*state.db_pool,
        &dm_channel_ref.host,
        dm_channel_ref.id,
    )
    .await?;
    check_group(&dm_channel)?;
    // First, since it forgets an earlier account with the name
    let user = users::get_by_ref(state, user_ref.clone()).await?;
    // The actor checks this again. Checking first keeps the user's home host
    // from caching a new membership over the one they have.
    if queries::dm_channels::find_role(&*state.db_pool, dm_channel.id, user_ref)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(format!(
            "{user_ref} is already a member of the group DM channel"
        )));
    }
    let mut remote_user = None;
    let mut cached = Ok(());
    let is_remote = state.config.locality(&user.host).is_remote();
    if is_remote {
        remote_user = Some(user);
        let now = crate::db::now();
        let membership = DmChannelMembership {
            dm_channel,
            user_ref: user_ref.clone(),
            role: new_membership.role,
            joined_at: now,
            updated_at: now,
            synced_at: None,
        };
        (_, cached) = cache_on_home_hosts(state, vec![membership]).await;
    }
    let created = match cached {
        Ok(()) => {
            state
                .actors
                .create_dm_membership(
                    dm_channel_ref.id,
                    user_ref.clone(),
                    new_membership.role,
                    remote_user,
                    session.authorization(),
                )
                .await
        }
        Err(error) => Err(error),
    };
    match created {
        Ok(membership) => {
            state
                .presence
                .joined(user_ref.clone(), dm_channel_ref.clone().into());
            Ok(membership)
        }
        Err(error) => {
            // Their home host may have cached a membership they don't have.
            if is_remote
                && let Err(error) = state
                    .actors
                    .settle_dm_membership(dm_channel_ref.id, user_ref.clone())
                    .await
            {
                log::warn!(
                    "Failed to settle {user_ref}'s membership in DM channel {dm_channel_ref}: {error}"
                );
            }
            Err(error)
        }
    }
}

/// Change the role of a group DM channel's member.
pub async fn update_membership(
    state: &AppState,
    session: &Session,
    dm_channel_ref: &DmChannelRef,
    user_ref: UserRef,
    membership_update: DmChannelMembershipUpdate,
) -> ApiResult<FullDmChannelMembership> {
    if let Locality::Remote(host) = state.config.locality(&dm_channel_ref.host)
    {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmMembershipsUpdate {
                dm_channel_id: dm_channel_ref.id,
                user_ref,
                membership_update,
            },
            FederationWsReply::DmMembershipsUpdate(membership) => membership
        );
    }
    let dm_channel = queries::dm_channels::get_by_id(
        &*state.db_pool,
        &dm_channel_ref.host,
        dm_channel_ref.id,
    )
    .await?;
    check_group(&dm_channel)?;
    state
        .actors
        .update_dm_membership(
            dm_channel_ref.id,
            user_ref,
            membership_update,
            session.authorization(),
        )
        .await
}

/// Remove a member from a group DM channel, which members may do to leave.
pub async fn delete_membership(
    state: &AppState,
    session: &Session,
    dm_channel_ref: &DmChannelRef,
    user_ref: &UserRef,
) -> ApiResult<()> {
    if let Locality::Remote(host) = state.config.locality(&dm_channel_ref.host)
    {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::DmMembershipsDelete {
                dm_channel_id: dm_channel_ref.id,
                user_ref: user_ref.clone(),
            },
            FederationWsReply::DmMembershipsDelete => ()
        );
    }
    let dm_channel = queries::dm_channels::get_by_id(
        &*state.db_pool,
        &dm_channel_ref.host,
        dm_channel_ref.id,
    )
    .await?;
    check_group(&dm_channel)?;
    state
        .actors
        .delete_dm_membership(
            dm_channel_ref.id,
            user_ref.clone(),
            session.authorization(),
        )
        .await?;
    state.presence.left(user_ref.clone());
    Ok(())
}

/// Only the home host of one of a one-to-one DM channel's users owns it.
fn check_one_to_one_host(dm_channel: &DmChannel) -> ApiResult<()> {
    if let DmChannelContent::OneToOne { user_refs } = &dm_channel.content
        && !user_refs
            .iter()
            .any(|user_ref| user_ref.host == dm_channel.host)
    {
        return Err(ApiError::BadRequest(
            "Only one of its users' home hosts owns a one-to-one DM channel"
                .into(),
        ));
    }
    Ok(())
}

/// A cached membership of a one-to-one DM channel must be on the home host of
/// one of its users, and be one of theirs.
fn check_one_to_one_membership(
    membership: &DmChannelMembership,
) -> ApiResult<()> {
    check_one_to_one_host(&membership.dm_channel)?;
    if let DmChannelContent::OneToOne { user_refs } =
        &membership.dm_channel.content
        && !user_refs.contains(&membership.user_ref)
    {
        return Err(ApiError::BadRequest(format!(
            "{} is not in the one-to-one DM channel",
            membership.user_ref
        )));
    }
    Ok(())
}

/// One-to-one DM channels keep their two members.
fn check_group(dm_channel: &DmChannel) -> ApiResult<()> {
    if dm_channel.kind() != DmChannelKind::Group {
        return Err(ApiError::BadRequest(
            "Only group DM channels' members can change".into(),
        ));
    }
    Ok(())
}

/// Auth requirements for DM channel operations. Requirements on a remote DM
/// channel hold here, since its owning host checks them.
pub mod auth {
    use super::*;
    use crate::{auth::Requirement as Req, or};

    pub fn create() -> Req {
        Req::Client
    }

    pub fn get_by_id(dm_channel_ref: DmChannelRef) -> Req {
        Req::DmChannelMember(dm_channel_ref).client_only()
    }

    pub fn update(dm_channel_ref: DmChannelRef) -> Req {
        Req::DmChannelAdmin(dm_channel_ref).client_only()
    }

    /// Only users themselves list their DM channels.
    pub fn get_by_user(user_ref: UserRef) -> Req {
        Req::User(user_ref).client_only()
    }

    pub fn get_members(dm_channel_ref: DmChannelRef) -> Req {
        Req::DmChannelMember(dm_channel_ref).client_only()
    }

    pub fn create_membership(new_membership: &NewDmChannelMembership) -> Req {
        create_membership_base(new_membership).client_only()
    }

    pub fn update_membership(dm_channel_ref: DmChannelRef) -> Req {
        Req::DmChannelAdmin(dm_channel_ref).client_only()
    }

    pub fn delete(dm_channel_ref: DmChannelRef, user_ref: UserRef) -> Req {
        delete_base(dm_channel_ref, user_ref).client_only()
    }

    /// Members add members, and admins add admins.
    fn create_membership_base(new_membership: &NewDmChannelMembership) -> Req {
        let dm_channel_ref = new_membership.dm_channel_ref.clone();
        match new_membership.role {
            DmChannelRole::Member => Req::DmChannelMember(dm_channel_ref),
            DmChannelRole::Admin => Req::DmChannelAdmin(dm_channel_ref),
        }
    }

    /// Members leave, and admins remove anyone.
    pub(crate) fn delete_base(
        dm_channel_ref: DmChannelRef,
        user_ref: UserRef,
    ) -> Req {
        or!(
            crate::and!(
                Req::User(user_ref),
                Req::DmChannelMember(dm_channel_ref.clone())
            ),
            Req::DmChannelAdmin(dm_channel_ref)
        )
    }

    pub mod federated {
        use super::*;

        /// The DM channel is created for the delegated user.
        pub fn create() -> Req {
            Req::Federation
        }

        pub fn get_by_id(dm_channel_ref: DmChannelRef) -> Req {
            Req::DmChannelMember(dm_channel_ref).federated_only()
        }

        pub fn update(dm_channel_ref: DmChannelRef) -> Req {
            Req::DmChannelAdmin(dm_channel_ref).federated_only()
        }

        pub fn get_members(dm_channel_ref: DmChannelRef) -> Req {
            Req::DmChannelMember(dm_channel_ref).federated_only()
        }

        pub fn create_membership(
            new_membership: &NewDmChannelMembership,
        ) -> Req {
            create_membership_base(new_membership).federated_only()
        }

        pub fn update_membership(dm_channel_ref: DmChannelRef) -> Req {
            Req::DmChannelAdmin(dm_channel_ref).federated_only()
        }

        pub fn delete(dm_channel_ref: DmChannelRef, user_ref: UserRef) -> Req {
            delete_base(dm_channel_ref, user_ref).federated_only()
        }

        /// Only the DM channel's owning host, which `cache` checks.
        pub fn cache() -> Req {
            Req::Federation
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(subject: &str) -> UserRef {
        UserRef::parse_subject(subject).unwrap()
    }

    fn dm_channel(host: &str, content: DmChannelContent) -> DmChannel {
        let now = crate::db::now();
        DmChannel {
            id: DmChannelId::new(),
            host: Host::parse(host).unwrap(),
            content,
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Between ana@a.example and ben@b.example.
    fn one_to_one(host: &str) -> DmChannel {
        dm_channel(
            host,
            DmChannelContent::OneToOne {
                user_refs: [user("ana@a.example"), user("ben@b.example")],
            },
        )
    }

    fn membership(
        dm_channel: &DmChannel,
        user_ref: UserRef,
    ) -> DmChannelMembership {
        DmChannelMembership {
            dm_channel: dm_channel.clone(),
            user_ref,
            role: DmChannelRole::Member,
            joined_at: dm_channel.created_at,
            updated_at: dm_channel.created_at,
            synced_at: None,
        }
    }

    #[test]
    fn only_a_users_home_host_owns_a_one_to_one_dm_channel() {
        for host in ["a.example", "b.example"] {
            check_one_to_one_host(&one_to_one(host)).unwrap();
        }
        let result = check_one_to_one_host(&one_to_one("m.example"));
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        // Groups may be on any host.
        let group =
            dm_channel("m.example", DmChannelContent::Group { title: None });
        check_one_to_one_host(&group).unwrap();
    }

    #[test]
    fn cached_one_to_one_memberships_are_its_users_on_its_users_hosts() {
        let dm_channel = one_to_one("b.example");
        check_one_to_one_membership(&membership(
            &dm_channel,
            user("ana@a.example"),
        ))
        .unwrap();
        for membership in [
            // Another user on the same home host.
            membership(&dm_channel, user("cat@a.example")),
            // One of its users, but made up by a third host.
            membership(&one_to_one("m.example"), user("ana@a.example")),
        ] {
            let result = check_one_to_one_membership(&membership);
            assert!(
                matches!(result, Err(ApiError::BadRequest(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn peers_only_cache_their_own_dm_channels_for_local_users() {
        let config = HostConfig::for_test(String::new());
        let local = config.public_host().clone();
        let sender = Host::parse("b.example").unwrap();
        let group = dm_channel(
            sender.as_str(),
            DmChannelContent::Group { title: None },
        );
        let ana = UserRef::new("ana".into(), local);
        check_cache(&config, &sender, &[membership(&group, ana.clone())])
            .unwrap();

        let other_host = Host::parse("m.example").unwrap();
        let result = check_cache(
            &config,
            &other_host,
            &[membership(&group, ana.clone())],
        );
        assert!(matches!(result, Err(ApiError::AuthError(_))), "{result:?}");
        let result = check_cache(
            &config,
            &sender,
            &[membership(&group, user("ben@b.example"))],
        );
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
    }

    #[test]
    fn new_dm_channels_follow_their_kinds_rules() {
        let mut config = HostConfig::for_test(String::new());
        config.max_group_dm_members = 2;
        let ana = user("ana@a.example");

        let result = members(
            &config,
            ana.clone(),
            &NewDmChannel::OneToOne {
                user_ref: ana.clone(),
            },
        );
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");

        // The creator counts toward the limit, once.
        let group = |user_refs: Vec<UserRef>| NewDmChannel::Group {
            title: None,
            user_refs,
        };
        let ben = user("ben@b.example");
        let (_, group_members) = members(
            &config,
            ana.clone(),
            &group(vec![ana.clone(), ben.clone()]),
        )
        .unwrap();
        assert_eq!(
            group_members,
            [
                (ana.clone(), DmChannelRole::Admin),
                (ben.clone(), DmChannelRole::Member)
            ]
        );
        let result =
            members(&config, ana, &group(vec![ben, user("cat@c.example")]));
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
    }

    #[test]
    fn one_to_one_dm_channels_keep_their_members() {
        let result = check_group(&one_to_one("a.example"));
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
    }
}
