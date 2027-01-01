use axum::{
    Json,
    extract::{MatchedPath, Request},
    http::{Method, StatusCode, header::HOST},
    middleware::Next,
    response::{IntoResponse, Response},
};
use runelink_types::capability::{
    Capability, CapabilityDiscovery, CapabilityVersion, HTTP_CAPABILITY_HEADER,
    VersionedCapability, catalog_supports, supported_capabilities,
    versions::{
        NEGOTIATION_VERSION, assets, auth, channels, dm_channels,
        dm_memberships, logins, memberships, messages, profiles, reactions,
        read_positions, server_bans, server_invites, servers, threads, users,
    },
};
use runelink_types::host::Host;
use serde::Serialize;

use crate::capabilities::{client_websocket, federation_websocket, http};

pub async fn discovery() -> Json<CapabilityDiscovery> {
    Json(CapabilityDiscovery {
        negotiation_version: NEGOTIATION_VERSION,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        http: supported_capabilities(http),
        client_websocket: supported_capabilities(client_websocket),
        federation_websocket: supported_capabilities(federation_websocket),
    })
}

pub async fn require_capability(request: Request, next: Next) -> Response {
    let Some(path) = request.extensions().get::<MatchedPath>() else {
        return next.run(request).await;
    };
    let Some(required) = required_capability(request.method(), path.as_str())
    else {
        return next.run(request).await;
    };
    let Some(value) = request.headers().get(HTTP_CAPABILITY_HEADER) else {
        return capability_error(
            StatusCode::BAD_REQUEST,
            "missing_capability",
            format!("Missing {HTTP_CAPABILITY_HEADER} header"),
        );
    };
    let Ok(value) = value.to_str() else {
        return capability_error(
            StatusCode::BAD_REQUEST,
            "invalid_capability",
            format!("Invalid {HTTP_CAPABILITY_HEADER} header"),
        );
    };
    let Some((capability, version)) = value.rsplit_once('@') else {
        return capability_error(
            StatusCode::BAD_REQUEST,
            "invalid_capability",
            format!("Invalid {HTTP_CAPABILITY_HEADER} header"),
        );
    };
    let Ok(version) = version.parse() else {
        return capability_error(
            StatusCode::BAD_REQUEST,
            "invalid_capability",
            format!("Invalid {HTTP_CAPABILITY_HEADER} header"),
        );
    };
    let capability = Capability::from(capability);
    if capability != required.capability {
        return unsupported_capability(
            &required.capability,
            format!("Expected the {} capability", required.capability),
        );
    }
    let requested = capability.with_version(version);
    if !required.supports(&requested) || !catalog_supports(http, &requested) {
        let supported_versions = http(&required.capability);
        if !supported_versions.is_empty() {
            log::warn!(
                "HTTP {} {} requested {requested}, but this host supports versions {supported_versions:?}",
                request.method(),
                path.as_str(),
            );
        }
        // Canonical, as clients may name the default port
        let host = request
            .headers()
            .get(HOST)
            .and_then(|host| host.to_str().ok())
            .and_then(|host| Host::parse(host).ok())
            .map_or_else(|| "This host".to_owned(), |host| host.to_string());
        return unsupported_capability(
            &required.capability,
            format!(
                "{host}: {} for {} (requested {})",
                runelink_types::capability::incompatibility_reason(
                    &[version],
                    supported_versions
                ),
                requested.capability,
                version
            ),
        );
    }
    next.run(request).await
}

fn required_capability(
    method: &Method,
    path: &str,
) -> Option<RequiredCapability> {
    match (method, path) {
        (&Method::POST, "/auth/signup") => {
            required(Capability::AuthSignup, auth::SIGNUP_VERSIONS)
        }
        (&Method::POST, "/auth/token") => {
            required(Capability::AuthToken, auth::TOKEN_VERSIONS)
        }
        (&Method::GET, "/logins")
        | (&Method::GET, "/sessions")
        | (&Method::GET, "/linked_accounts")
        | (&Method::POST, "/apps/authorizations/preview") => {
            required(Capability::LoginsRead, logins::READ_VERSIONS)
        }
        (&Method::POST, "/logins/api_tokens")
        | (&Method::POST, "/logins/password")
        | (&Method::POST, "/linked_accounts")
        | (&Method::POST, "/linked_accounts/sessions")
        | (&Method::POST, "/apps/authorizations")
        | (&Method::PATCH, "/logins/api_tokens/{id}")
        | (&Method::DELETE, "/logins/{id}")
        | (&Method::DELETE, "/sessions/{id}") => {
            required(Capability::LoginsWrite, logins::WRITE_VERSIONS)
        }
        (&Method::GET, "/users") | (&Method::GET, "/users/{host}/{name}") => {
            required(Capability::UsersRead, users::READ_VERSIONS)
        }
        (&Method::POST, "/users") => {
            required(Capability::UsersCreate, users::CREATE_VERSIONS)
        }
        (&Method::PATCH, "/users/{host}/{name}") => {
            required(Capability::UsersUpdate, users::UPDATE_VERSIONS)
        }
        (&Method::DELETE, "/users/{host}/{name}") => {
            required(Capability::UsersDelete, users::DELETE_VERSIONS)
        }
        (&Method::GET, "/users/{host}/{name}/servers")
        | (&Method::GET, "/servers/{host}/{id}/users")
        | (&Method::GET, "/servers/{host}/{id}/users/{user_host}/{name}") => {
            required(Capability::MembershipsRead, memberships::READ_VERSIONS)
        }
        (&Method::POST, "/servers/{host}/{id}/users")
        | (&Method::PATCH, "/servers/{host}/{id}/users/{user_host}/{name}")
        | (&Method::DELETE, "/servers/{host}/{id}/users/{user_host}/{name}")
        | (
            &Method::PATCH,
            "/servers/{host}/{id}/users/{user_host}/{name}/profile",
        ) => {
            required(Capability::MembershipsWrite, memberships::WRITE_VERSIONS)
        }
        (&Method::POST, "/dm_channels") => {
            required(Capability::DmChannelsCreate, dm_channels::CREATE_VERSIONS)
        }
        (&Method::GET, "/dm_channels/{host}/{id}") => {
            required(Capability::DmChannelsRead, dm_channels::READ_VERSIONS)
        }
        (&Method::PATCH, "/dm_channels/{host}/{id}") => {
            required(Capability::DmChannelsUpdate, dm_channels::UPDATE_VERSIONS)
        }
        (&Method::GET, "/users/{host}/{name}/dm_channels")
        | (&Method::GET, "/dm_channels/{host}/{id}/users") => required(
            Capability::DmMembershipsRead,
            dm_memberships::READ_VERSIONS,
        ),
        (&Method::POST, "/dm_channels/{host}/{id}/users")
        | (
            &Method::PATCH | &Method::DELETE,
            "/dm_channels/{host}/{id}/users/{user_host}/{name}",
        ) => required(
            Capability::DmMembershipsWrite,
            dm_memberships::WRITE_VERSIONS,
        ),
        (&Method::GET, "/servers")
        | (&Method::GET, "/servers/{host}/{id}")
        | (&Method::GET, "/servers/{host}/{id}/preview")
        | (&Method::GET, "/servers/{host}/{id}/with_channels") => {
            required(Capability::ServersRead, servers::READ_VERSIONS)
        }
        (&Method::GET, "/servers/joined") => required(
            Capability::ServersReadJoined,
            servers::READ_JOINED_VERSIONS,
        ),
        (&Method::POST, "/servers") => {
            required(Capability::ServersCreate, servers::CREATE_VERSIONS)
        }
        (&Method::PATCH, "/servers/{host}/{id}") => {
            required(Capability::ServersUpdate, servers::UPDATE_VERSIONS)
        }
        (&Method::DELETE, "/servers/{host}/{id}") => {
            required(Capability::ServersDelete, servers::DELETE_VERSIONS)
        }
        (&Method::POST, "/servers/{host}/{id}/move") => {
            required(Capability::ServersMove, servers::MOVE_VERSIONS)
        }
        (&Method::GET, "/servers/{host}/{id}/invites") => required(
            Capability::ServerInvitesRead,
            server_invites::READ_VERSIONS,
        ),
        (&Method::POST, "/servers/{host}/{id}/invites")
        | (&Method::PATCH, "/servers/{host}/{id}/invites/{invite_code}")
        | (
            &Method::POST,
            "/servers/{host}/{id}/invites/{invite_code}/revoke",
        ) => required(
            Capability::ServerInvitesWrite,
            server_invites::WRITE_VERSIONS,
        ),
        (&Method::GET, "/servers/{host}/{id}/bans") => {
            required(Capability::ServerBansRead, server_bans::READ_VERSIONS)
        }
        (&Method::POST, "/servers/{host}/{id}/bans")
        | (&Method::DELETE, "/servers/{host}/{id}/bans/{banned_host}") => {
            required(Capability::ServerBansWrite, server_bans::WRITE_VERSIONS)
        }
        (&Method::GET, "/channels")
        | (&Method::GET, "/servers/{host}/{id}/channels")
        | (&Method::GET, "/channels/{host}/{id}")
        | (&Method::GET, "/channels/{host}/{id}/document") => {
            required(Capability::ChannelsRead, channels::READ_VERSIONS)
        }
        (&Method::POST, "/servers/{host}/{id}/channels") => {
            required(Capability::ChannelsCreate, channels::CREATE_VERSIONS)
        }
        (&Method::PATCH, "/channels/{host}/{id}")
        | (&Method::PATCH, "/channels/{host}/{id}/document") => {
            required(Capability::ChannelsUpdate, channels::UPDATE_VERSIONS)
        }
        (&Method::DELETE, "/channels/{host}/{id}") => {
            required(Capability::ChannelsDelete, channels::DELETE_VERSIONS)
        }
        (&Method::POST, "/channels/{host}/{id}/move") => {
            required(Capability::ChannelsMove, channels::MOVE_VERSIONS)
        }
        (&Method::GET, "/text_channels/{host}/{id}/messages")
        | (&Method::GET, "/messages/{host}/{id}") => {
            required(Capability::MessagesRead, messages::READ_VERSIONS)
        }
        (&Method::POST, "/text_channels/{host}/{id}/messages") => {
            required(Capability::MessagesCreate, messages::CREATE_VERSIONS)
        }
        (&Method::PATCH, "/messages/{host}/{id}") => {
            required(Capability::MessagesUpdate, messages::UPDATE_VERSIONS)
        }
        (&Method::DELETE, "/messages/{host}/{id}") => {
            required(Capability::MessagesDelete, messages::DELETE_VERSIONS)
        }
        (&Method::GET, "/messages/{host}/{id}/reactions/{emoji}") => {
            required(Capability::ReactionsRead, reactions::READ_VERSIONS)
        }
        (&Method::PUT, "/messages/{host}/{id}/reactions/{emoji}")
        | (&Method::DELETE, "/messages/{host}/{id}/reactions/{emoji}") => {
            required(Capability::ReactionsWrite, reactions::WRITE_VERSIONS)
        }
        (&Method::GET, "/profiles/{host}/{id}") => {
            required(Capability::ProfilesRead, profiles::READ_VERSIONS)
        }
        (&Method::POST, "/servers/{host}/{id}/profiles")
        | (&Method::POST, "/dm_channels/{host}/{id}/profiles")
        | (&Method::PATCH, "/profiles/{host}/{id}") => {
            required(Capability::ProfilesWrite, profiles::WRITE_VERSIONS)
        }
        (&Method::POST, "/text_channels/{host}/{id}/assets")
        | (&Method::POST, "/assets/{host}/{id}/complete")
        | (&Method::DELETE, "/assets/{host}/{id}")
        | (&Method::PATCH, "/users/{host}/{name}/asset_limits")
        | (&Method::PATCH, "/text_channels/{host}/{id}/asset_limits") => {
            required(Capability::AssetsWrite, assets::WRITE_VERSIONS)
        }
        (&Method::POST, "/assets/{host}/urls")
        | (&Method::GET, "/users/{host}/{name}/asset_limits")
        | (&Method::GET, "/text_channels/{host}/{id}/asset_limits") => {
            required(Capability::AssetsRead, assets::READ_VERSIONS)
        }
        (&Method::GET, "/read_positions")
        | (&Method::GET, "/text_channels/{host}/{id}/read_position") => {
            required(
                Capability::ReadPositionsRead,
                read_positions::READ_VERSIONS,
            )
        }
        (&Method::POST, "/messages/{host}/{id}/read")
        | (&Method::POST, "/messages/{host}/{id}/read_mark") => required(
            Capability::ReadPositionsWrite,
            read_positions::WRITE_VERSIONS,
        ),
        (&Method::GET, "/channels/{host}/{id}/threads")
        | (&Method::GET, "/servers/{host}/{id}/threads")
        | (&Method::GET, "/threads/{host}/{id}") => {
            required(Capability::ThreadsRead, threads::READ_VERSIONS)
        }
        (&Method::POST, "/channels/{host}/{id}/threads") => {
            required(Capability::ThreadsCreate, threads::CREATE_VERSIONS)
        }
        (&Method::PATCH, "/threads/{host}/{id}") => {
            required(Capability::ThreadsUpdate, threads::UPDATE_VERSIONS)
        }
        (&Method::DELETE, "/threads/{host}/{id}") => {
            required(Capability::ThreadsDelete, threads::DELETE_VERSIONS)
        }
        (&Method::POST, "/threads/{host}/{id}/join")
        | (&Method::POST, "/threads/{host}/{id}/leave") => required(
            Capability::ThreadMembershipsWrite,
            threads::MEMBERSHIPS_WRITE_VERSIONS,
        ),
        _ => None,
    }
}

fn required(
    capability: Capability,
    versions: &'static [CapabilityVersion],
) -> Option<RequiredCapability> {
    Some(RequiredCapability {
        capability,
        versions,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct RequiredCapability {
    capability: Capability,
    versions: &'static [CapabilityVersion],
}

impl RequiredCapability {
    fn supports(&self, requested: &VersionedCapability) -> bool {
        self.capability == requested.capability
            && self.versions.contains(&requested.version)
    }
}

#[derive(Serialize)]
struct CapabilityError {
    code: &'static str,
    message: String,
}

fn capability_error(
    status: StatusCode,
    code: &'static str,
    message: String,
) -> Response {
    (status, Json(CapabilityError { code, message })).into_response()
}

fn unsupported_capability(
    capability: &Capability,
    message: String,
) -> Response {
    let body = serde_json::json!({
        "code": "unsupported_capability",
        "message": message,
        "capability": capability,
        "supported_versions": http(capability),
    });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn http_rejections_report_supported_versions() {
        let app = axum::Router::new()
            .route("/users", axum::routing::get(|| async { "ok" }))
            .route_layer(axum::middleware::from_fn(require_capability));
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::new();
        for (header, expected) in [
            ("users.read@2020.01.01", "client needs updating"),
            ("users.read@2099.01.01", "host needs updating"),
            ("ping@2026.10.16", "Expected the users.read capability"),
        ] {
            let response = client
                .get(format!("http://{address}/users"))
                .header(HTTP_CAPABILITY_HEADER, header)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(body["code"], "unsupported_capability");
            assert_eq!(body["capability"], "users.read");
            assert_eq!(
                body["supported_versions"],
                serde_json::json!(http(&Capability::UsersRead))
            );
            assert!(body["message"].as_str().unwrap().contains(expected));
        }
        task.abort();
    }

    #[test]
    fn maps_http_operations_to_semantic_capabilities() {
        assert_eq!(
            required_capability(&Method::POST, "/auth/token"),
            required(Capability::AuthToken, auth::TOKEN_VERSIONS)
        );
        assert_eq!(
            required_capability(
                &Method::GET,
                "/text_channels/{host}/{id}/messages",
            ),
            required(Capability::MessagesRead, messages::READ_VERSIONS)
        );
        assert_eq!(
            required_capability(
                &Method::POST,
                "/text_channels/{host}/{id}/messages",
            ),
            required(Capability::MessagesCreate, messages::CREATE_VERSIONS)
        );
        assert_eq!(
            required_capability(&Method::DELETE, "/messages/{host}/{id}"),
            required(Capability::MessagesDelete, messages::DELETE_VERSIONS)
        );
        assert_eq!(
            required_capability(&Method::POST, "/channels/{host}/{id}/move"),
            required(Capability::ChannelsMove, channels::MOVE_VERSIONS)
        );
    }

    #[test]
    fn accepts_any_required_version() {
        const V1: CapabilityVersion = CapabilityVersion::new(2026, 10, 16);
        const V2: CapabilityVersion = V1.with_revision(1);
        const V3: CapabilityVersion = CapabilityVersion::new(2026, 10, 17);
        let required = RequiredCapability {
            capability: Capability::MessagesRead,
            versions: &[V1, V2],
        };

        assert!(required.supports(&Capability::MessagesRead.with_version(V1)));
        assert!(required.supports(&Capability::MessagesRead.with_version(V2)));
        assert!(!required.supports(&Capability::MessagesRead.with_version(V3)));
    }

    #[test]
    fn leaves_bootstrap_endpoints_unversioned() {
        assert_eq!(required_capability(&Method::GET, "/ping"), None);
        assert_eq!(
            required_capability(&Method::GET, "/.well-known/runelink"),
            None
        );
    }
}
