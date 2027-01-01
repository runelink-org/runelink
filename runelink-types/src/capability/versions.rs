pub const NEGOTIATION_VERSION: u16 = 1;

pub mod system {
    use crate::capability::CapabilityVersion;

    pub const CONNECTION_STATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const PING_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);

    pub const CONNECTION_STATE_VERSIONS: &[CapabilityVersion] =
        &[CONNECTION_STATE_VERSION];
    pub const PING_VERSIONS: &[CapabilityVersion] = &[PING_VERSION];
}

pub mod assets {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 31);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 27);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 27);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod auth {
    use crate::capability::CapabilityVersion;

    pub const AUTHENTICATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const DISCOVERY_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const SIGNUP_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const TOKEN_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);

    pub const AUTHENTICATE_VERSIONS: &[CapabilityVersion] =
        &[AUTHENTICATE_VERSION];
    pub const DISCOVERY_VERSIONS: &[CapabilityVersion] = &[DISCOVERY_VERSION];
    pub const SIGNUP_VERSIONS: &[CapabilityVersion] = &[SIGNUP_VERSION];
    pub const TOKEN_VERSIONS: &[CapabilityVersion] = &[TOKEN_VERSION];
}

pub mod channels {
    use crate::capability::CapabilityVersion;
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const DELETE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 27);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const MOVE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const DELETE_VERSIONS: &[CapabilityVersion] = &[DELETE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const MOVE_VERSIONS: &[CapabilityVersion] = &[MOVE_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
}

pub mod dm_channels {
    use crate::capability::CapabilityVersion;

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 30);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 30);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 30);
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 30);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];
}

pub mod dm_memberships {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 30);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod logins {
    use crate::capability::CapabilityVersion;

    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2027, 1, 1);

    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod memberships {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod messages {
    use crate::capability::CapabilityVersion;
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const DELETE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 18);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 18);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 31);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const DELETE_VERSIONS: &[CapabilityVersion] = &[DELETE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
}

pub mod presence {
    use crate::capability::CapabilityVersion;

    pub const STATUS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 28);

    pub const STATUS_VERSIONS: &[CapabilityVersion] = &[STATUS_VERSION];

    pub const TYPING_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 28);

    pub const TYPING_VERSIONS: &[CapabilityVersion] = &[TYPING_VERSION];
}

pub mod profiles {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod reactions {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 31);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2027, 1, 1);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 31);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod read_positions {
    use crate::capability::CapabilityVersion;

    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 27);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 19);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 19);

    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod server_bans {
    use crate::capability::CapabilityVersion;

    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);

    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod server_invites {
    use crate::capability::CapabilityVersion;

    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);

    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const WRITE_VERSIONS: &[CapabilityVersion] = &[WRITE_VERSION];
}

pub mod servers {
    use crate::capability::CapabilityVersion;
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const DELETE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 11, 27);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 25);
    pub const MOVE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 26);
    pub const READ_JOINED_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const DELETE_VERSIONS: &[CapabilityVersion] = &[DELETE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const MOVE_VERSIONS: &[CapabilityVersion] = &[MOVE_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const READ_JOINED_VERSIONS: &[CapabilityVersion] =
        &[READ_JOINED_VERSION];
}

pub mod threads {
    use crate::capability::CapabilityVersion;

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const DELETE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 18);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 18);
    pub const MEMBERSHIPS_WRITE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 19);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 19);
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 18);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const DELETE_VERSIONS: &[CapabilityVersion] = &[DELETE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const MEMBERSHIPS_WRITE_VERSIONS: &[CapabilityVersion] =
        &[MEMBERSHIPS_WRITE_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];
}

pub mod users {
    use crate::capability::CapabilityVersion;

    pub const CREATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const DELETE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 10, 16);
    pub const EVENTS_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 24);
    pub const READ_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);
    pub const UPDATE_VERSION: CapabilityVersion =
        CapabilityVersion::new(2026, 12, 30);

    pub const CREATE_VERSIONS: &[CapabilityVersion] = &[CREATE_VERSION];
    pub const DELETE_VERSIONS: &[CapabilityVersion] = &[DELETE_VERSION];
    pub const EVENTS_VERSIONS: &[CapabilityVersion] = &[EVENTS_VERSION];
    pub const READ_VERSIONS: &[CapabilityVersion] = &[READ_VERSION];
    pub const UPDATE_VERSIONS: &[CapabilityVersion] = &[UPDATE_VERSION];
}
