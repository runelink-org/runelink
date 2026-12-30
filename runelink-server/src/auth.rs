#![allow(dead_code)]

use axum::http::HeaderMap;
use runelink_types::{
    channel::TextChannelOwner,
    dm_channel::{DmChannelRef, DmChannelRole},
    host::Host,
    server::{ServerRef, ServerRole},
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

    /// Check the requirement, returning why it fails, if it does.
    async fn check(
        &self,
        auth: &Authorization,
        config: &HostConfig,
        facts: &mut impl Facts,
    ) -> ApiResult<Option<String>> {
        match self {
            Requirement::Client => {
                if !matches!(auth.principal, Some(Principal::Client(_))) {
                    return Ok(Some("Client auth required".into()));
                }
            }

            Requirement::Federation => {
                if !matches!(auth.principal, Some(Principal::Federation(_))) {
                    return Ok(Some("Federation auth required".into()));
                }
            }

            Requirement::FederatedUser(expected) => {
                let Some(Principal::Federation(federation)) = &auth.principal
                else {
                    return Ok(Some("Federation auth required".into()));
                };
                if federation.user_ref() != Some(expected) {
                    return Ok(Some("Invalid delegated federated user".into()));
                }
            }

            Requirement::User(expected) => {
                let user = auth.user(facts).await?;
                if !user.is_some_and(|user| user.as_ref() == *expected) {
                    return Ok(Some("Invalid user".into()));
                }
            }

            Requirement::HostAdmin => {
                let user = auth.user(facts).await?;
                if !user.is_some_and(|user| user.is_admin()) {
                    return Ok(Some("Host admin only".into()));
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
                    return Ok(Some("Not in a server or DM channel".into()));
                };
                if auth.user_ref.as_ref() != Some(author) {
                    return Ok(Some("Invalid user".into()));
                }
                let reader = owner_reader(config.public_host(), owner);
                return Box::pin(reader.check(auth, config, facts)).await;
            }

            Requirement::Always => {
                return Ok(None);
            }

            Requirement::Never => {
                return Ok(Some("Requirement can not be satisfied".into()));
            }

            Requirement::And(reqs) => {
                for req in reqs {
                    if let Some(error) =
                        Box::pin(req.check(auth, config, facts)).await?
                    {
                        return Ok(Some(error));
                    }
                }
            }

            Requirement::Or(reqs) => {
                if reqs.is_empty() {
                    return Ok(Some("No requirements".into()));
                }
                let mut errors = Vec::<String>::new();
                for req in reqs {
                    match Box::pin(req.check(auth, config, facts)).await? {
                        Some(error) => errors.push(error),
                        None => return Ok(None),
                    }
                }
                let combined_error = match errors.as_slice() {
                    [error] => error.clone(),
                    errors => errors
                        .iter()
                        .map(|e| format!("({e})"))
                        .collect::<Vec<String>>()
                        .join(" and "),
                };
                return Ok(Some(combined_error));
            }
        }
        Ok(None)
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
    /// requests for remote ones are forwarded to it.
    async fn check_role(
        &self,
        config: &HostConfig,
        facts: &mut impl Facts,
        host: &Host,
        owner: TextChannelOwner,
        needed: Role,
    ) -> ApiResult<Option<String>> {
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
        let owner = match owner {
            TextChannelOwner::Server(_) => "Server",
            TextChannelOwner::DmChannel(_) => "DM channel",
        };
        let needed = match needed {
            Role::Member => "member",
            Role::Admin => "admin",
        };
        Ok(Some(format!("{owner} {needed} only")))
    }

    /// Also require `requirement`, for checks that depend on an actor's state.
    pub fn and(mut self, requirement: Requirement) -> Self {
        self.requirement = and!(self.requirement, requirement);
        self
    }

    /// Check the requirement, failing with an auth error if it does not hold.
    pub async fn check(
        &self,
        config: &HostConfig,
        facts: &mut impl Facts,
    ) -> ApiResult<()> {
        match self.requirement.check(self, config, facts).await? {
            Some(error) => Err(ApiError::AuthError(error)),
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
            ApiError::AuthError("The request must be for a user".into())
        })
    }

    /// How the user is logged in, for requests made by clients.
    pub fn client_auth(&self) -> ApiResult<&ClientAuth> {
        match &self.principal {
            Principal::Client(auth) => Ok(auth),
            Principal::Federation(_) => {
                Err(ApiError::AuthError("Client auth required".into()))
            }
        }
    }

    /// Require that a delegated user exists locally.
    /// Returns an error if the user reference is missing or the user is not in the DB.
    pub async fn require_user(&mut self, state: &AppState) -> ApiResult<User> {
        let user_ref = self.user_ref.clone().ok_or_else(|| {
            ApiError::AuthError("No delegated user in session".into())
        })?;
        let user = self.lookup_user(state).await?.ok_or_else(|| {
            ApiError::AuthError(format!("User {user_ref} not found locally"))
        })?;
        Ok(user)
    }
}

/// Check that a user may use this host, which can be limited to some users.
pub fn check_allowed(config: &HostConfig, user_ref: &UserRef) -> ApiResult<()> {
    match &config.allowed_users {
        Some(users) if !users.contains(user_ref) => Err(ApiError::AuthError(
            format!("{user_ref} isn't allowed to use this host"),
        )),
        _ => Ok(()),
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
    if let Some(user_ref) = &user_ref {
        check_allowed(&state.config, user_ref)?;
    }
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
