#![allow(dead_code)]

use axum::http::HeaderMap;
use runelink_types::{
    channel::TextChannelOwner,
    dm_channel::{DmChannelRef, DmChannelRole},
    host::Host,
    server::{Server, ServerId, ServerRef, ServerRole},
    user::{User, UserRef},
};

use crate::{
    bearer_auth::{ClientAuth, FederationAuth},
    config::HostConfig,
    error::{ApiError, ApiResult},
    ops::messages::auth::owner_reader,
    queries,
    state::AppState,
};

/// Macro to construct an `And` requirement.
/// Example: `and!(Requirement::Client, Requirement::User(user_ref))`
#[macro_export]
macro_rules! and {
    () => {
        $crate::auth::Requirement::And(vec![])
    };
    ( $( $req:expr ),+ $(,)? ) => {
        $crate::auth::Requirement::And(vec![ $( $req ),+ ])
    };
}

/// Macro to construct an `Or` requirement.
/// Example: `or!(Requirement::Client, Requirement::Federation)`
#[macro_export]
macro_rules! or {
    () => {
        $crate::auth::Requirement::Or(vec![])
    };
    ( $( $req:expr ),+ $(,)? ) => {
        $crate::auth::Requirement::Or(vec![ $( $req ),+ ])
    };
}

#[derive(Clone, Debug)]
pub enum Principal {
    Client(ClientAuth),
    Federation(FederationAuth),
}

impl Principal {
    pub async fn from_client_headers(
        headers: &HeaderMap,
        state: &AppState,
    ) -> ApiResult<Self> {
        let auth = ClientAuth::from_headers(headers, state).await?;
        Ok(Self::Client(auth))
    }
}

#[derive(Clone, Debug)]
pub enum Requirement {
    /// Must be authenticated with a client token.
    Client,
    /// Must be authenticated with a federation token.
    Federation,
    /// Must be a delegated federated user with the referenced identity.
    FederatedUser(UserRef),
    /// Must be a user with the referenced identity.
    User(UserRef),
    /// Must be this user, as others may not know that the resource exists.
    KnownTo(UserRef),
    /// Must be a host admin.
    HostAdmin,
    /// Must be a member of the referenced server.
    ServerMember(ServerRef),
    /// Must be an admin of the referenced server.
    ServerAdmin(ServerRef),
    /// Must be a member of the referenced DM channel.
    DmChannelMember(DmChannelRef),
    /// Must be an admin of the referenced group DM channel.
    DmChannelAdmin(DmChannelRef),
    /// Must be this user, and a reader of the server or DM channel whose actor
    /// checks this. Never satisfied elsewhere.
    Poster(UserRef),
    /// A requirement that will always be satisfied.
    Always,
    /// A requirement that will never be satisfied.
    Never,
    /// Must satisfy all sub-requirements.
    And(Vec<Requirement>),
    /// Must satisfy at least one sub-requirement.
    Or(Vec<Requirement>),
}

impl Requirement {
    pub fn or_admin(self) -> Self {
        // Checked last, since it is rarely the requirement that holds.
        or!(self, Requirement::HostAdmin)
    }

    pub fn client_only(self) -> Self {
        and!(Requirement::Client, self)
    }

    pub fn federated_only(self) -> Self {
        and!(Requirement::Federation, self)
    }

    /// Check the requirement, returning how it is refused, if it fails.
    async fn check(
        &self,
        auth: &Authorization,
        config: &HostConfig,
        facts: &mut impl Facts,
    ) -> ApiResult<Option<Refusal>> {
        match self {
            Requirement::Client => {
                if !matches!(auth.principal, Some(Principal::Client(_))) {
                    return Ok(Some(Refusal::only("users' clients")));
                }
            }

            Requirement::Federation => {
                if !matches!(auth.principal, Some(Principal::Federation(_))) {
                    return Ok(Some(Refusal::only("peer hosts")));
                }
            }

            Requirement::FederatedUser(expected) => {
                let Some(Principal::Federation(federation)) = &auth.principal
                else {
                    return Ok(Some(Refusal::only("peer hosts")));
                };
                if federation.user_ref() != Some(expected) {
                    return Ok(Some(Refusal::only(ITS_USER)));
                }
            }

            Requirement::User(expected) => {
                let user = auth.user(facts).await?;
                if !user.is_some_and(|user| user.as_ref() == *expected) {
                    return Ok(Some(Refusal::only(ITS_USER)));
                }
            }

            Requirement::KnownTo(expected) => {
                let user = Requirement::User(expected.clone());
                let refusal = Box::pin(user.check(auth, config, facts)).await?;
                return Ok(refusal.map(|_| Refusal::NotFound));
            }

            Requirement::HostAdmin => {
                let user = auth.user(facts).await?;
                if !user.is_some_and(|user| user.is_admin()) {
                    return Ok(Some(Refusal::only("host admins")));
                }
            }

            Requirement::ServerMember(server_ref) => {
                let owner = TextChannelOwner::Server(server_ref.id);
                return auth
                    .check_role(
                        config,
                        facts,
                        &server_ref.host,
                        owner,
                        Role::Member,
                    )
                    .await;
            }

            Requirement::ServerAdmin(server_ref) => {
                let owner = TextChannelOwner::Server(server_ref.id);
                return auth
                    .check_role(
                        config,
                        facts,
                        &server_ref.host,
                        owner,
                        Role::Admin,
                    )
                    .await;
            }

            Requirement::DmChannelMember(dm_channel_ref) => {
                let owner = TextChannelOwner::DmChannel(dm_channel_ref.id);
                return auth
                    .check_role(
                        config,
                        facts,
                        &dm_channel_ref.host,
                        owner,
                        Role::Member,
                    )
                    .await;
            }

            Requirement::DmChannelAdmin(dm_channel_ref) => {
                let owner = TextChannelOwner::DmChannel(dm_channel_ref.id);
                return auth
                    .check_role(
                        config,
                        facts,
                        &dm_channel_ref.host,
                        owner,
                        Role::Admin,
                    )
                    .await;
            }

            Requirement::Poster(author) => {
                let Some(owner) = facts.owner() else {
                    return Ok(Some(Refusal::Forbidden(Vec::new())));
                };
                let reader = owner_reader(config.public_host(), owner);
                let refusal =
                    Box::pin(reader.check(auth, config, facts)).await?;
                if refusal.is_none() && auth.user_ref.as_ref() != Some(author) {
                    return Ok(Some(Refusal::only(ITS_USER)));
                }
                return Ok(refusal);
            }

            Requirement::Always => {
                return Ok(None);
            }

            Requirement::Never => {
                return Ok(Some(Refusal::Forbidden(Vec::new())));
            }

            Requirement::And(reqs) => {
                // All are checked even if one fails, in case another hides
                // that the resource exists.
                let mut refusal = None;
                for req in reqs {
                    match Box::pin(req.check(auth, config, facts)).await? {
                        Some(Refusal::NotFound) => {
                            return Ok(Some(Refusal::NotFound));
                        }
                        failed => refusal = refusal.or(failed),
                    }
                }
                return Ok(refusal);
            }

            Requirement::Or(reqs) => {
                let mut allowed = Vec::new();
                let mut is_hidden = false;
                for req in reqs {
                    match Box::pin(req.check(auth, config, facts)).await? {
                        Some(Refusal::Forbidden(who)) => allowed.extend(who),
                        Some(Refusal::NotFound) => is_hidden = true,
                        None => return Ok(None),
                    }
                }
                return Ok(Some(if is_hidden {
                    Refusal::NotFound
                } else {
                    Refusal::Forbidden(allowed)
                }));
            }
        }
        Ok(None)
    }
}

/// Whoever a resource belongs to, without naming them to others.
const ITS_USER: &str = "the user it belongs to";

/// How a requirement that fails is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Only these may, if anyone.
    Forbidden(Vec<&'static str>),
    /// The user may not know whether the resource exists, so they are told
    /// the same as if it didn't.
    NotFound,
}

impl Refusal {
    fn only(who: &'static str) -> Self {
        Self::Forbidden(vec![who])
    }
}

impl From<Refusal> for ApiError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Forbidden(who) if who.is_empty() => {
                Self::Forbidden("Nobody can do this".into())
            }
            Refusal::Forbidden(who) => Self::Forbidden(format!(
                "Only {} can do this",
                who.join(" or ")
            )),
            Refusal::NotFound => Self::NotFound,
        }
    }
}

/// The state that requirements are checked against. Requests are checked once
/// against the database before they are queued, and mutations again inside
/// their actor against its current state, so that a permission revoked
/// meanwhile is always respected. Whether a user may post is only checked by
/// the actor.
pub trait Facts: Send {
    /// The server or DM channel whose actor checks this, if one does.
    fn owner(&self) -> Option<TextChannelOwner> {
        None
    }

    /// The user, if they exist on this host.
    fn user(
        &mut self,
        user_ref: &UserRef,
    ) -> impl Future<Output = ApiResult<Option<User>>> + Send;

    /// The user's role in a server or local DM channel, if they are a
    /// member.
    fn role(
        &mut self,
        host: &Host,
        owner: TextChannelOwner,
        user_ref: &UserRef,
    ) -> impl Future<Output = ApiResult<Option<Role>>> + Send;

    /// A local server.
    fn server(
        &mut self,
        config: &HostConfig,
        server_id: ServerId,
    ) -> impl Future<Output = ApiResult<Server>> + Send;
}

/// A member's role in a server or DM channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Member,
    Admin,
}

impl From<ServerRole> for Role {
    fn from(role: ServerRole) -> Self {
        match role {
            ServerRole::Member => Self::Member,
            ServerRole::Admin => Self::Admin,
        }
    }
}

impl From<DmChannelRole> for Role {
    fn from(role: DmChannelRole) -> Self {
        match role {
            DmChannelRole::Member => Self::Member,
            DmChannelRole::Admin => Self::Admin,
        }
    }
}

impl From<Role> for ServerRole {
    fn from(role: Role) -> Self {
        match role {
            Role::Member => Self::Member,
            Role::Admin => Self::Admin,
        }
    }
}

impl From<Role> for DmChannelRole {
    fn from(role: Role) -> Self {
        match role {
            Role::Member => Self::Member,
            Role::Admin => Self::Admin,
        }
    }
}

/// Who a request acts for and what it was authorized with, so that the
/// requirement can be checked again where the request runs.
#[derive(Clone, Debug)]
pub struct Authorization {
    principal: Option<Principal>,
    user_ref: Option<UserRef>,
    requirement: Requirement,
}

impl Authorization {
    /// For changes made by the host itself rather than for a request.
    pub fn host() -> Self {
        Self {
            principal: None,
            user_ref: None,
            requirement: Requirement::Always,
        }
    }

    /// A user's request with no principal, for tests of what actors check.
    #[cfg(test)]
    pub fn for_test_user(user_ref: UserRef, requirement: Requirement) -> Self {
        Self {
            principal: None,
            user_ref: Some(user_ref),
            requirement,
        }
    }

    /// The user the request acts for, whether or not they exist on this host.
    pub fn user_ref(&self) -> Option<&UserRef> {
        self.user_ref.as_ref()
    }

    /// The requesting user, if they exist on this host.
    async fn user(&self, facts: &mut impl Facts) -> ApiResult<Option<User>> {
        match &self.user_ref {
            Some(user_ref) => facts.user(user_ref).await,
            None => Ok(None),
        }
    }

    /// Check that the requesting user has at least `needed` in an owner. The
    /// owning host checks roles in its own servers and DM channels, and
    /// requests for remote ones are forwarded to it. Those who aren't members
    /// can't tell an unlisted server or a DM channel from a missing one.
    async fn check_role(
        &self,
        config: &HostConfig,
        facts: &mut impl Facts,
        host: &Host,
        owner: TextChannelOwner,
        needed: Role,
    ) -> ApiResult<Option<Refusal>> {
        if config.locality(host).is_remote() {
            return Ok(None);
        }
        let role = match &self.user_ref {
            Some(user_ref) => facts.role(host, owner, user_ref).await?,
            None => None,
        };
        let holds = match needed {
            Role::Member => role.is_some(),
            Role::Admin => role == Some(Role::Admin),
        };
        if holds {
            return Ok(None);
        }
        let is_known = role.is_some()
            || match owner {
                TextChannelOwner::Server(server_id) => {
                    facts.server(config, server_id).await?.is_listed()
                }
                TextChannelOwner::DmChannel(_) => false,
            };
        if !is_known {
            return Ok(Some(Refusal::NotFound));
        }
        Ok(Some(Refusal::only(match (owner, needed) {
            (TextChannelOwner::Server(_), Role::Member) => "server members",
            (TextChannelOwner::Server(_), Role::Admin) => "server admins",
            (TextChannelOwner::DmChannel(_), Role::Member) => {
                "DM channel members"
            }
            (TextChannelOwner::DmChannel(_), Role::Admin) => {
                "DM channel admins"
            }
        })))
    }

    /// Also require `requirement`, for checks that depend on an actor's state.
    pub fn and(mut self, requirement: Requirement) -> Self {
        self.requirement = and!(self.requirement, requirement);
        self
    }

    /// Check the requirement, failing as it is refused if it does not hold.
    pub async fn check(
        &self,
        config: &HostConfig,
        facts: &mut impl Facts,
    ) -> ApiResult<()> {
        match self.requirement.check(self, config, facts).await? {
            Some(refusal) => Err(refusal.into()),
            None => Ok(()),
        }
    }
}

/// Facts read from the database. Only its request's own user is ever looked
/// up, so one cached user is enough.
struct DbFacts<'a> {
    state: &'a AppState,
    user: Option<Option<User>>,
}

impl Facts for DbFacts<'_> {
    async fn user(&mut self, user_ref: &UserRef) -> ApiResult<Option<User>> {
        if self.user.is_none() {
            let user = queries::users::find_by_ref(
                &*self.state.db_pool,
                user_ref.clone(),
            )
            .await?;
            self.user = Some(user);
        }
        Ok(self.user.clone().flatten())
    }

    async fn role(
        &mut self,
        _host: &Host,
        owner: TextChannelOwner,
        user_ref: &UserRef,
    ) -> ApiResult<Option<Role>> {
        // `check_role` leaves roles on other hosts to them
        let pool = &*self.state.db_pool;
        Ok(match owner {
            TextChannelOwner::Server(server_id) => {
                queries::memberships::find_role(pool, server_id, user_ref)
                    .await?
                    .map(Role::from)
            }
            TextChannelOwner::DmChannel(dm_channel_id) => {
                queries::dm_channels::find_role(pool, dm_channel_id, user_ref)
                    .await?
                    .map(Role::from)
            }
        })
    }

    async fn server(
        &mut self,
        config: &HostConfig,
        server_id: ServerId,
    ) -> ApiResult<Server> {
        queries::servers::get_by_id(&*self.state.db_pool, config, server_id)
            .await
    }
}

/// Session represents the authenticated context for a request.
///
/// For client auth, the user is always local, but can have been deleted since
/// they signed in.
/// For federation auth, the user reference may or may not exist locally.
#[derive(Clone, Debug)]
pub struct Session {
    /// The authenticated principal (Client or Federation)
    pub principal: Principal,
    /// Optional delegated user reference (always present for client auth, optional for federation)
    pub user_ref: Option<UserRef>,
    /// Cached user lookup result (None = not looked up, Some(None) = looked up but not found, Some(Some(user)) = found)
    cached_user: Option<Option<User>>,
    /// What the request was authorized with
    authorization: Authorization,
}

impl Session {
    /// What this request was authorized with, for actors to check again.
    pub fn authorization(&self) -> Authorization {
        self.authorization.clone()
    }

    /// Whether the request also meets `requirement`, for parts of it that are
    /// left out otherwise.
    pub async fn meets(
        &self,
        state: &AppState,
        requirement: Requirement,
    ) -> ApiResult<bool> {
        let mut facts = DbFacts {
            state,
            user: self.cached_user.clone(),
        };
        let error = requirement
            .check(&self.authorization, &state.config, &mut facts)
            .await?;
        Ok(error.is_none())
    }

    /// Perform a lazy DB lookup of the delegated user (cached).
    /// Returns Ok(None) if the user does not exist locally.
    pub async fn lookup_user(
        &mut self,
        state: &AppState,
    ) -> ApiResult<Option<User>> {
        // If already cached, return the cached result
        if let Some(cached) = &self.cached_user {
            return Ok(cached.clone());
        }
        // No user delegated
        let Some(user_ref) = &self.user_ref else {
            self.cached_user = Some(None);
            return Ok(None);
        };
        let user =
            queries::users::find_by_ref(&*state.db_pool, user_ref.clone())
                .await?;
        self.cached_user = Some(user.clone());
        Ok(user)
    }

    /// The user the request is for, failing if it is for a host alone.
    pub fn require_user_ref(&self) -> ApiResult<&UserRef> {
        self.user_ref.as_ref().ok_or_else(|| {
            ApiError::Forbidden("The request must be for a user".into())
        })
    }

    /// How the user is logged in, for requests made by clients.
    pub fn client_auth(&self) -> ApiResult<&ClientAuth> {
        match &self.principal {
            Principal::Client(auth) => Ok(auth),
            Principal::Federation(_) => {
                Err(ApiError::Forbidden("Only clients can do this".into()))
            }
        }
    }

    /// Require that a delegated user exists locally.
    /// Returns an error if the user reference is missing or the user is not in the DB.
    pub async fn require_user(&mut self, state: &AppState) -> ApiResult<User> {
        let user_ref = self.user_ref.clone().ok_or_else(|| {
            ApiError::Forbidden("The request must be for a user".into())
        })?;
        let user = self.lookup_user(state).await?.ok_or_else(|| {
            ApiError::Forbidden(format!("User {user_ref} not found locally"))
        })?;
        Ok(user)
    }
}

/// Authorization engine (shared).
pub async fn authorize(
    state: &AppState,
    principal: Principal,
    req: Requirement,
) -> ApiResult<Session> {
    // Extract user identity from the principal (no DB lookups yet)
    let user_ref = match &principal {
        Principal::Client(auth) => Some(auth.user_ref.clone()),
        Principal::Federation(auth) => auth.user_ref().cloned(),
    };
    let authorization = Authorization {
        principal: Some(principal.clone()),
        user_ref: user_ref.clone(),
        requirement: req,
    };
    let mut facts = DbFacts { state, user: None };
    authorization.check(&state.config, &mut facts).await?;
    let cached_user = if user_ref.is_some() {
        facts.user
    } else {
        // Not delegated
        Some(None)
    };
    let session = Session {
        principal,
        user_ref,
        cached_user,
        authorization,
    };
    Ok(session)
}
