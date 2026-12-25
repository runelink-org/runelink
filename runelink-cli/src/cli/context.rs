use reqwest::{Client, StatusCode};
use runelink_client::requests;
use runelink_types::{
    API_TOKEN_PREFIX, Host, LinkedAccountLogin, TokenResponse, UserRef,
};
use serde::Serialize;
use std::io::{ErrorKind, Write};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::cli::input::{can_prompt, read_password};
use crate::error::CliError;
use crate::storage::{AccountConfig, AppConfig, TryGetHost, resolve_api_url};
use crate::storage_auth::{AccountAuth, AuthCache};
use crate::util::{ShowIds, UserNames, parse_optional_host_input};

const MAX_PASSWORD_ATTEMPTS: u32 = 3;

/// What the user sees in their list of sessions
const SESSION_NAME: &str = "Runelink CLI";

/// Linked accounts often have no password.
const LINKED_LOGIN_HINT: &str = "To log in to a linked account, run `rune \
    account linked login` with the account that manages it.";

pub struct CliContext<'a> {
    pub client: &'a Client,
    pub config: &'a mut AppConfig,
    pub auth_cache: &'a mut AuthCache,
    pub account: Option<&'a AccountConfig>,
    /// The account named with `--account`, which may not be saved yet
    pub requested_account: Option<UserRef>,
    pub strict_input: bool,
    /// Show hosts of servers, DMs, and usernames in lists, prompts, and confirmations
    pub show_hosts: bool,
    /// Show usernames instead of display names
    pub show_usernames: bool,
    /// Which IDs to show in lists, prompts, and other output
    pub show_ids: ShowIds,
    /// Show all threads in lists and prompts, not only the active ones the
    /// user is in
    pub all_threads: bool,
    /// Print returned data as JSON, and nothing else, on stdout
    pub json: bool,
}

impl<'a> CliContext<'a> {
    pub fn user_names(&self) -> UserNames {
        UserNames {
            show_usernames: self.show_usernames,
            show_hosts: self.show_hosts,
        }
    }

    /// Prints `value` as JSON with `--json`, or otherwise runs `human` to
    /// print it as text.
    pub fn output(
        &self,
        value: &impl Serialize,
        human: impl FnOnce(),
    ) -> Result<(), CliError> {
        if self.json {
            let json = serde_json::to_string_pretty(value)?;
            // A reader such as `head` may close the pipe early
            if let Err(e) = writeln!(std::io::stdout().lock(), "{json}")
                && e.kind() != ErrorKind::BrokenPipe
            {
                return Err(e.into());
            }
        } else {
            human();
        }
        Ok(())
    }

    /// Prints a message that has no JSON form, such as a confirmation,
    /// unless `--json` is set.
    pub fn message(&self, message: impl std::fmt::Display) {
        if !self.json {
            println!("{message}");
        }
    }

    pub async fn home_api_url(&mut self) -> Result<String, CliError> {
        let host = self.account.try_get_host()?.clone();
        resolve_api_url(self.client, self.config, &host).await
    }

    pub fn home_host(&self) -> Result<&Host, CliError> {
        self.account.try_get_host()
    }

    /// The host that `host` names, or the home host if it is not given.
    pub fn resource_host(&self, host: Option<&str>) -> Result<Host, CliError> {
        match parse_optional_host_input(host, self.strict_input)? {
            Some(host) => Ok(host),
            None => Ok(self.home_host()?.clone()),
        }
    }

    pub async fn get_access_token(&mut self) -> Result<String, CliError> {
        let account = self.account.ok_or(CliError::MissingAccount)?;
        let api_url = self.home_api_url().await?;
        self.get_access_token_for(&account.user_ref, &api_url).await
    }

    pub async fn get_access_token_for(
        &mut self,
        user_ref: &UserRef,
        api_url: &str,
    ) -> Result<String, CliError> {
        let Some(auth) = self.auth_cache.get(user_ref) else {
            eprintln!("Not logged in: {user_ref}");
            return self.login_with_password(user_ref, None).await;
        };

        let now = OffsetDateTime::now_utc().unix_timestamp();
        if let Some(access_token) = &auth.access_token {
            if let Some(expires_at) = auth.expires_at {
                if expires_at > now + 60 {
                    return Ok(access_token.clone());
                }
            } else {
                return Ok(access_token.clone());
            }
        }

        match self.refresh_access_token(user_ref, api_url).await? {
            Some(access_token) => Ok(access_token),
            None => {
                eprintln!("Session expired: {user_ref}");
                self.login_with_password(user_ref, None).await
            }
        }
    }

    /// Returns whether the home host still accepts the stored credentials
    /// for `user_ref`, refreshing its cached access token if so.
    pub async fn check_session(
        &mut self,
        user_ref: &UserRef,
    ) -> Result<bool, CliError> {
        if !self.auth_cache.has_auth(user_ref) {
            return Ok(false);
        }
        let api_url =
            resolve_api_url(self.client, self.config, &user_ref.host).await?;
        if let Some(AccountAuth {
            refresh_token: None,
            access_token: Some(api_token),
            ..
        }) = self.auth_cache.get(user_ref)
        {
            return match requests::auth::userinfo(
                self.client,
                &api_url,
                api_token,
            )
            .await
            {
                Ok(_) => Ok(true),
                Err(runelink_client::Error::Status(
                    StatusCode::UNAUTHORIZED,
                    _,
                )) => Ok(false),
                Err(error) => Err(error.into()),
            };
        }
        Ok(self
            .refresh_access_token(user_ref, &api_url)
            .await?
            .is_some())
    }

    /// Asks the home host for a new access token with the stored refresh
    /// token and caches it. Returns `None` when there are no stored
    /// credentials or the host rejects them.
    pub async fn refresh_access_token(
        &mut self,
        user_ref: &UserRef,
        api_url: &str,
    ) -> Result<Option<String>, CliError> {
        // Other commands may have refreshed and replaced tokens since this one
        // loaded the cache, so it is reloaded before reading and saving them.
        *self.auth_cache = AuthCache::load()?;
        let Some(mut auth) = self.auth_cache.get(user_ref).cloned() else {
            return Ok(None);
        };
        let Some(sent_refresh_token) = auth.refresh_token.clone() else {
            return Ok(None);
        };
        let token_response = match requests::auth::token_refresh(
            self.client,
            api_url,
            &sent_refresh_token,
            auth.scope.as_deref(),
            auth.client_id.as_deref(),
        )
        .await
        {
            Ok(response) => response,
            // Older hosts answer 404 for unknown refresh tokens
            Err(runelink_client::Error::Status(
                StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND,
                _,
            )) => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        let now = OffsetDateTime::now_utc().unix_timestamp();
        auth.access_token = Some(token_response.access_token.clone());
        auth.expires_at = Some(now + token_response.expires_in);
        if !token_response.refresh_token.is_empty() {
            auth.refresh_token = Some(token_response.refresh_token);
        }

        // Keep a logout, or a newer token from another command, made while
        // this refresh was in flight.
        *self.auth_cache = AuthCache::load()?;
        if self.auth_cache.get(user_ref).is_some_and(|stored| {
            stored.refresh_token.as_ref() == Some(&sent_refresh_token)
        }) {
            self.auth_cache.set(user_ref, auth);
            self.auth_cache.save()?;
        }

        Ok(Some(token_response.access_token))
    }

    /// Logs in with `password`, or prompts for it (re-prompting on empty or
    /// rejected input like sudo). Stores the new tokens and returns the
    /// access token.
    pub async fn login_with_password(
        &mut self,
        user_ref: &UserRef,
        password: Option<String>,
    ) -> Result<String, CliError> {
        if password.is_none() && !can_prompt() {
            return Err(CliError::AuthenticationFailed(format!(
                "Cannot prompt for the password of {user_ref} without a \
                 terminal or with --non-interactive. Run `rune login \
                 --account {user_ref} --password-stdin`. {LINKED_LOGIN_HINT}"
            )));
        }

        let api_url =
            resolve_api_url(self.client, self.config, &user_ref.host).await?;
        // TODO: Don't generate a random client_id for each session
        let client_id = Uuid::new_v4().to_string();

        let attempts = if password.is_some() {
            1
        } else {
            MAX_PASSWORD_ATTEMPTS
        };
        let mut token_response = None;
        for attempt in 0..attempts {
            if attempt > 0 {
                eprintln!("Sorry, try again.");
            }
            let password = match &password {
                Some(password) => password.clone(),
                None => match read_password("Password: ")? {
                    Some(password) => password,
                    None => continue,
                },
            };
            match requests::auth::token_password(
                self.client,
                &api_url,
                &user_ref.name,
                &password,
                None,
                Some(&client_id),
                Some(SESSION_NAME),
            )
            .await
            {
                Ok(response) => {
                    token_response = Some(response);
                    break;
                }
                Err(runelink_client::Error::Status(
                    StatusCode::UNAUTHORIZED,
                    _,
                )) => {}
                Err(runelink_client::Error::Status(
                    StatusCode::NOT_FOUND,
                    _,
                )) => {
                    return Err(CliError::NotFound(format!(
                        "Account not found on host, or it has no password: \
                         {user_ref}. {LINKED_LOGIN_HINT}"
                    )));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let token_response = token_response.ok_or_else(|| {
            CliError::AuthenticationFailed(if password.is_some() {
                "Incorrect password.".into()
            } else {
                format!("{MAX_PASSWORD_ATTEMPTS} incorrect password attempts.")
            })
        })?;

        let access_token = token_response.access_token.clone();
        self.store_session(user_ref, token_response, client_id)?;
        Ok(access_token)
    }

    /// Logs in to an account that is linked to the current one.
    pub async fn login_with_link(
        &mut self,
        user_ref: &UserRef,
    ) -> Result<(), CliError> {
        let api_url = self.home_api_url().await?;
        let access_token = self.get_access_token().await?;
        let client_id = Uuid::new_v4().to_string();
        let token_response = requests::logins::log_in_linked_account(
            self.client,
            &api_url,
            &access_token,
            &LinkedAccountLogin {
                name: user_ref.name.clone(),
                client_id: Some(client_id.clone()),
                session_name: Some(SESSION_NAME.into()),
            },
        )
        .await?;
        self.store_session(user_ref, token_response, client_id)
    }

    fn store_session(
        &mut self,
        user_ref: &UserRef,
        tokens: TokenResponse,
        client_id: String,
    ) -> Result<(), CliError> {
        *self.auth_cache = AuthCache::load()?;
        self.auth_cache.set(
            user_ref,
            AccountAuth {
                refresh_token: Some(tokens.refresh_token),
                access_token: Some(tokens.access_token),
                expires_at: Some(
                    OffsetDateTime::now_utc().unix_timestamp()
                        + tokens.expires_in,
                ),
                client_id: Some(client_id),
                scope: None,
            },
        );
        self.auth_cache.save()
    }

    /// Logs in with an API token, which is stored after checking that it
    /// belongs to `user_ref`.
    pub async fn login_with_token(
        &mut self,
        user_ref: &UserRef,
        token: String,
    ) -> Result<(), CliError> {
        // An access token would work too, but only until it expires.
        if !token.starts_with(API_TOKEN_PREFIX) {
            return Err(CliError::InvalidArgument(format!(
                "Expected an API token, which starts with {API_TOKEN_PREFIX}."
            )));
        }
        let api_url =
            resolve_api_url(self.client, self.config, &user_ref.host).await?;
        let user_info =
            requests::auth::userinfo(self.client, &api_url, &token).await?;
        if user_info.sub != user_ref.as_subject() {
            return Err(CliError::AuthenticationFailed(format!(
                "The API token belongs to {}.",
                user_info.sub
            )));
        }
        *self.auth_cache = AuthCache::load()?;
        self.auth_cache.set(
            user_ref,
            AccountAuth {
                refresh_token: None,
                access_token: Some(token),
                expires_at: None,
                client_id: None,
                scope: None,
            },
        );
        self.auth_cache.save()
    }

    /// Ends the stored session on the home host. API tokens stay valid, as
    /// they may be used elsewhere too.
    pub async fn end_session(
        &mut self,
        user_ref: &UserRef,
    ) -> Result<(), CliError> {
        let Some(AccountAuth {
            refresh_token: Some(_),
            access_token: cached_access_token,
            ..
        }) = self.auth_cache.get(user_ref).cloned()
        else {
            return Ok(());
        };
        let api_url =
            resolve_api_url(self.client, self.config, &user_ref.host).await?;
        // The cached access token can outlast the refresh token, such as when
        // something else that has a copy of the credentials refreshed them.
        let Some(access_token) = self
            .refresh_access_token(user_ref, &api_url)
            .await?
            .or(cached_access_token)
        else {
            return Ok(());
        };
        let sessions = match requests::logins::fetch_sessions(
            self.client,
            &api_url,
            &access_token,
        )
        .await
        {
            // It has ended already
            Err(runelink_client::Error::Status(
                StatusCode::UNAUTHORIZED,
                _,
            )) => return Ok(()),
            result => result?,
        };
        if let Some(session) = sessions.iter().find(|session| session.current) {
            requests::logins::delete_session(
                self.client,
                &api_url,
                &access_token,
                session.id,
            )
            .await?;
        }
        Ok(())
    }
}
