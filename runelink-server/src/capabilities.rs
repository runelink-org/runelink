use runelink_types::capability::{
    Capability, CapabilityCatalog, CapabilityVersion, NegotiatedCapabilities,
    SupportedCapabilities,
    versions::{
        assets, auth, channels, dm_channels, dm_memberships, logins,
        memberships, messages, presence, profiles, reactions, read_positions,
        server_bans, server_invites, servers, system, threads, users,
    },
};

pub const fn client_websocket(
    capability: &Capability,
) -> &'static [CapabilityVersion] {
    match capability {
        Capability::AssetsEvents => assets::EVENTS_VERSIONS,
        Capability::AssetsRead => assets::READ_VERSIONS,
        Capability::AssetsWrite => assets::WRITE_VERSIONS,
        Capability::AuthAuthenticate => auth::AUTHENTICATE_VERSIONS,
        Capability::AuthDiscovery => auth::DISCOVERY_VERSIONS,
        Capability::AuthRegisterClient => &[],
        Capability::AuthSignup => auth::SIGNUP_VERSIONS,
        Capability::AuthToken => auth::TOKEN_VERSIONS,
        Capability::AuthUserinfo => &[],
        Capability::ChannelsUpdate => channels::UPDATE_VERSIONS,
        Capability::ChannelsCreate => channels::CREATE_VERSIONS,
        Capability::ChannelsDelete => channels::DELETE_VERSIONS,
        Capability::ChannelsEvents => channels::EVENTS_VERSIONS,
        Capability::ChannelsMove => channels::MOVE_VERSIONS,
        Capability::ChannelsRead => channels::READ_VERSIONS,
        Capability::ConnectionState => system::CONNECTION_STATE_VERSIONS,
        Capability::DmChannelsCreate => dm_channels::CREATE_VERSIONS,
        Capability::DmChannelsEvents => dm_channels::EVENTS_VERSIONS,
        Capability::DmChannelsRead => dm_channels::READ_VERSIONS,
        Capability::DmChannelsUpdate => dm_channels::UPDATE_VERSIONS,
        Capability::DmMembershipsEvents => dm_memberships::EVENTS_VERSIONS,
        Capability::DmMembershipsRead => dm_memberships::READ_VERSIONS,
        Capability::DmMembershipsWrite => dm_memberships::WRITE_VERSIONS,
        Capability::LoginsRead => logins::READ_VERSIONS,
        Capability::LoginsWrite => logins::WRITE_VERSIONS,
        Capability::MembershipsEvents => memberships::EVENTS_VERSIONS,
        Capability::MembershipsRead => memberships::READ_VERSIONS,
        Capability::MembershipsWrite => memberships::WRITE_VERSIONS,
        Capability::MessagesUpdate => messages::UPDATE_VERSIONS,
        Capability::MessagesCreate => messages::CREATE_VERSIONS,
        Capability::MessagesDelete => messages::DELETE_VERSIONS,
        Capability::MessagesEvents => messages::EVENTS_VERSIONS,
        Capability::MessagesRead => messages::READ_VERSIONS,
        Capability::Ping => system::PING_VERSIONS,
        Capability::PresenceStatus => presence::STATUS_VERSIONS,
        Capability::PresenceTyping => presence::TYPING_VERSIONS,
        Capability::ProfilesEvents => profiles::EVENTS_VERSIONS,
        Capability::ProfilesRead => profiles::READ_VERSIONS,
        Capability::ProfilesWrite => profiles::WRITE_VERSIONS,
        Capability::ReactionsEvents => reactions::EVENTS_VERSIONS,
        Capability::ReactionsRead => reactions::READ_VERSIONS,
        Capability::ReactionsWrite => reactions::WRITE_VERSIONS,
        Capability::ReadPositionsEvents => read_positions::EVENTS_VERSIONS,
        Capability::ReadPositionsRead => read_positions::READ_VERSIONS,
        Capability::ReadPositionsWrite => read_positions::WRITE_VERSIONS,
        Capability::ServerBansRead => server_bans::READ_VERSIONS,
        Capability::ServerBansWrite => server_bans::WRITE_VERSIONS,
        Capability::ServerInvitesRead => server_invites::READ_VERSIONS,
        Capability::ServerInvitesWrite => server_invites::WRITE_VERSIONS,
        Capability::ServersUpdate => servers::UPDATE_VERSIONS,
        Capability::ServersCreate => servers::CREATE_VERSIONS,
        Capability::ServersDelete => servers::DELETE_VERSIONS,
        Capability::ServersEvents => servers::EVENTS_VERSIONS,
        Capability::ServersMove => servers::MOVE_VERSIONS,
        Capability::ServersRead => servers::READ_VERSIONS,
        Capability::ServersReadJoined => servers::READ_JOINED_VERSIONS,
        Capability::ThreadMembershipsWrite => {
            threads::MEMBERSHIPS_WRITE_VERSIONS
        }
        Capability::ThreadsCreate => threads::CREATE_VERSIONS,
        Capability::ThreadsDelete => threads::DELETE_VERSIONS,
        Capability::ThreadsEvents => threads::EVENTS_VERSIONS,
        Capability::ThreadsRead => threads::READ_VERSIONS,
        Capability::ThreadsUpdate => threads::UPDATE_VERSIONS,
        Capability::UsersCreate => users::CREATE_VERSIONS,
        Capability::UsersDelete => users::DELETE_VERSIONS,
        Capability::UsersEvents => users::EVENTS_VERSIONS,
        Capability::UsersRead => users::READ_VERSIONS,
        Capability::UsersUpdate => users::UPDATE_VERSIONS,
        Capability::Unknown(_) => &[],
    }
}

pub const fn federation_websocket(
    capability: &Capability,
) -> &'static [CapabilityVersion] {
    match capability {
        Capability::AssetsEvents => assets::EVENTS_VERSIONS,
        Capability::AssetsRead => assets::READ_VERSIONS,
        Capability::AssetsWrite => assets::WRITE_VERSIONS,
        Capability::AuthAuthenticate => &[],
        Capability::AuthDiscovery => &[],
        Capability::AuthRegisterClient => &[],
        Capability::AuthSignup => &[],
        Capability::AuthToken => &[],
        Capability::AuthUserinfo => &[],
        Capability::ChannelsUpdate => channels::UPDATE_VERSIONS,
        Capability::ChannelsCreate => channels::CREATE_VERSIONS,
        Capability::ChannelsDelete => channels::DELETE_VERSIONS,
        Capability::ChannelsEvents => channels::EVENTS_VERSIONS,
        Capability::ChannelsMove => channels::MOVE_VERSIONS,
        Capability::ChannelsRead => channels::READ_VERSIONS,
        Capability::ConnectionState => system::CONNECTION_STATE_VERSIONS,
        Capability::DmChannelsCreate => dm_channels::CREATE_VERSIONS,
        Capability::DmChannelsEvents => dm_channels::EVENTS_VERSIONS,
        Capability::DmChannelsRead => dm_channels::READ_VERSIONS,
        Capability::DmChannelsUpdate => dm_channels::UPDATE_VERSIONS,
        Capability::DmMembershipsEvents => dm_memberships::EVENTS_VERSIONS,
        Capability::DmMembershipsRead => dm_memberships::READ_VERSIONS,
        Capability::DmMembershipsWrite => dm_memberships::WRITE_VERSIONS,
        Capability::LoginsRead => &[],
        Capability::LoginsWrite => &[],
        Capability::MembershipsEvents => memberships::EVENTS_VERSIONS,
        Capability::MembershipsRead => memberships::READ_VERSIONS,
        Capability::MembershipsWrite => memberships::WRITE_VERSIONS,
        Capability::MessagesUpdate => messages::UPDATE_VERSIONS,
        Capability::MessagesCreate => messages::CREATE_VERSIONS,
        Capability::MessagesDelete => messages::DELETE_VERSIONS,
        Capability::MessagesEvents => messages::EVENTS_VERSIONS,
        Capability::MessagesRead => messages::READ_VERSIONS,
        Capability::Ping => &[],
        Capability::PresenceStatus => presence::STATUS_VERSIONS,
        Capability::PresenceTyping => presence::TYPING_VERSIONS,
        Capability::ProfilesEvents => profiles::EVENTS_VERSIONS,
        Capability::ProfilesRead => profiles::READ_VERSIONS,
        Capability::ProfilesWrite => profiles::WRITE_VERSIONS,
        Capability::ReactionsEvents => reactions::EVENTS_VERSIONS,
        Capability::ReactionsRead => reactions::READ_VERSIONS,
        Capability::ReactionsWrite => reactions::WRITE_VERSIONS,
        Capability::ReadPositionsEvents => read_positions::EVENTS_VERSIONS,
        Capability::ReadPositionsRead => read_positions::READ_VERSIONS,
        Capability::ReadPositionsWrite => &[],
        Capability::ServerBansRead => server_bans::READ_VERSIONS,
        Capability::ServerBansWrite => server_bans::WRITE_VERSIONS,
        Capability::ServerInvitesRead => server_invites::READ_VERSIONS,
        Capability::ServerInvitesWrite => server_invites::WRITE_VERSIONS,
        Capability::ServersUpdate => servers::UPDATE_VERSIONS,
        Capability::ServersCreate => servers::CREATE_VERSIONS,
        Capability::ServersDelete => servers::DELETE_VERSIONS,
        Capability::ServersEvents => servers::EVENTS_VERSIONS,
        Capability::ServersMove => &[],
        Capability::ServersRead => servers::READ_VERSIONS,
        Capability::ServersReadJoined => servers::READ_JOINED_VERSIONS,
        Capability::ThreadMembershipsWrite => &[],
        Capability::ThreadsCreate => threads::CREATE_VERSIONS,
        Capability::ThreadsDelete => threads::DELETE_VERSIONS,
        Capability::ThreadsEvents => threads::EVENTS_VERSIONS,
        Capability::ThreadsRead => threads::READ_VERSIONS,
        Capability::ThreadsUpdate => threads::UPDATE_VERSIONS,
        Capability::UsersCreate => &[],
        Capability::UsersDelete => &[],
        Capability::UsersEvents => users::EVENTS_VERSIONS,
        Capability::UsersRead => users::READ_VERSIONS,
        Capability::UsersUpdate => &[],
        Capability::Unknown(_) => &[],
    }
}

pub const fn http(capability: &Capability) -> &'static [CapabilityVersion] {
    match capability {
        Capability::AssetsEvents => &[],
        Capability::AssetsRead => assets::READ_VERSIONS,
        Capability::AssetsWrite => assets::WRITE_VERSIONS,
        Capability::AuthAuthenticate => &[],
        Capability::AuthDiscovery => &[],
        Capability::AuthRegisterClient => &[],
        Capability::AuthSignup => auth::SIGNUP_VERSIONS,
        Capability::AuthToken => auth::TOKEN_VERSIONS,
        Capability::AuthUserinfo => &[],
        Capability::ChannelsUpdate => channels::UPDATE_VERSIONS,
        Capability::ChannelsCreate => channels::CREATE_VERSIONS,
        Capability::ChannelsDelete => channels::DELETE_VERSIONS,
        Capability::ChannelsEvents => &[],
        Capability::ChannelsMove => channels::MOVE_VERSIONS,
        Capability::ChannelsRead => channels::READ_VERSIONS,
        Capability::ConnectionState => &[],
        Capability::DmChannelsCreate => dm_channels::CREATE_VERSIONS,
        Capability::DmChannelsEvents => &[],
        Capability::DmChannelsRead => dm_channels::READ_VERSIONS,
        Capability::DmChannelsUpdate => dm_channels::UPDATE_VERSIONS,
        Capability::DmMembershipsEvents => &[],
        Capability::DmMembershipsRead => dm_memberships::READ_VERSIONS,
        Capability::DmMembershipsWrite => dm_memberships::WRITE_VERSIONS,
        Capability::LoginsRead => logins::READ_VERSIONS,
        Capability::LoginsWrite => logins::WRITE_VERSIONS,
        Capability::MembershipsEvents => &[],
        Capability::MembershipsRead => memberships::READ_VERSIONS,
        Capability::MembershipsWrite => memberships::WRITE_VERSIONS,
        Capability::MessagesUpdate => messages::UPDATE_VERSIONS,
        Capability::MessagesCreate => messages::CREATE_VERSIONS,
        Capability::MessagesDelete => messages::DELETE_VERSIONS,
        Capability::MessagesEvents => &[],
        Capability::MessagesRead => messages::READ_VERSIONS,
        Capability::Ping => &[],
        Capability::PresenceStatus => &[],
        Capability::PresenceTyping => &[],
        Capability::ProfilesEvents => &[],
        Capability::ProfilesRead => profiles::READ_VERSIONS,
        Capability::ProfilesWrite => profiles::WRITE_VERSIONS,
        Capability::ReactionsEvents => &[],
        Capability::ReactionsRead => reactions::READ_VERSIONS,
        Capability::ReactionsWrite => reactions::WRITE_VERSIONS,
        Capability::ReadPositionsEvents => &[],
        Capability::ReadPositionsRead => read_positions::READ_VERSIONS,
        Capability::ReadPositionsWrite => read_positions::WRITE_VERSIONS,
        Capability::ServerBansRead => server_bans::READ_VERSIONS,
        Capability::ServerBansWrite => server_bans::WRITE_VERSIONS,
        Capability::ServerInvitesRead => server_invites::READ_VERSIONS,
        Capability::ServerInvitesWrite => server_invites::WRITE_VERSIONS,
        Capability::ServersUpdate => servers::UPDATE_VERSIONS,
        Capability::ServersCreate => servers::CREATE_VERSIONS,
        Capability::ServersDelete => servers::DELETE_VERSIONS,
        Capability::ServersEvents => &[],
        Capability::ServersMove => servers::MOVE_VERSIONS,
        Capability::ServersRead => servers::READ_VERSIONS,
        Capability::ServersReadJoined => servers::READ_JOINED_VERSIONS,
        Capability::ThreadMembershipsWrite => {
            threads::MEMBERSHIPS_WRITE_VERSIONS
        }
        Capability::ThreadsCreate => threads::CREATE_VERSIONS,
        Capability::ThreadsDelete => threads::DELETE_VERSIONS,
        Capability::ThreadsEvents => &[],
        Capability::ThreadsRead => threads::READ_VERSIONS,
        Capability::ThreadsUpdate => threads::UPDATE_VERSIONS,
        Capability::UsersCreate => users::CREATE_VERSIONS,
        Capability::UsersDelete => users::DELETE_VERSIONS,
        Capability::UsersEvents => &[],
        Capability::UsersRead => users::READ_VERSIONS,
        Capability::UsersUpdate => users::UPDATE_VERSIONS,
        Capability::Unknown(_) => &[],
    }
}

const MAX_LOGGED_VERSIONS: usize = 8;

/// Logs offered capabilities this host supports, but at no common version.
pub fn log_version_mismatches(
    peer: &str,
    offered: &SupportedCapabilities,
    negotiated: &NegotiatedCapabilities,
    catalog: CapabilityCatalog,
) {
    for (capability, versions) in offered {
        let supported = catalog(capability);
        if !supported.is_empty()
            && !versions.is_empty()
            && !negotiated.contains_key(capability)
        {
            log::warn!(
                "{peer} offered {capability} versions {}, but this host supports versions {supported:?}",
                format_versions(versions)
            );
        }
    }
}

/// Formats untrusted peer version lists without unbounded log lines.
fn format_versions(versions: &[CapabilityVersion]) -> String {
    let shown = &versions[..versions.len().min(MAX_LOGGED_VERSIONS)];
    match versions.len() - shown.len() {
        0 => format!("{shown:?}"),
        hidden => format!("{shown:?} (+{hidden} more)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_version_lists() {
        let versions: Vec<_> = (0..10)
            .map(|revision| {
                CapabilityVersion::new(2026, 10, 16).with_revision(revision)
            })
            .collect();
        assert_eq!(
            format_versions(&versions[..2]),
            "[2026.10.16, 2026.10.16.1]"
        );
        assert_eq!(
            format_versions(&versions),
            "[2026.10.16, 2026.10.16.1, 2026.10.16.2, 2026.10.16.3, \
             2026.10.16.4, 2026.10.16.5, 2026.10.16.6, 2026.10.16.7] (+2 more)"
        );
    }
}
