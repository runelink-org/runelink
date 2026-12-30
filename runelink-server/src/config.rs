use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use runelink_client::validation::{validate_host, validate_username};
use runelink_types::{
    host::{DEFAULT_PORT, Host},
    ids::ResourceRef,
    user::UserRef,
};
use serde::Deserialize;
use url::Url;

use crate::asset_storage::StorageConfig;

pub type ConfigResult<T> = std::result::Result<T, ConfigError>;

#[derive(thiserror::Error, Debug)]
pub enum ConfigError {
    #[error("Failed to read config file `{0}`: {1}")]
    ReadConfigFile(PathBuf, #[source] std::io::Error),

    #[error("Failed to parse line {1} of config file `{0}`: {2}")]
    ParseConfigFile(PathBuf, usize, String),

    #[error("Config file `{0}` must contain at least one [[hosts]] entry")]
    NoHosts(PathBuf),

    #[error(
        "Config file `{0}` can't contain both [[hosts]] and [[servers]] entries, since [[servers]] is the old name for [[hosts]]"
    )]
    HostsAndServers(PathBuf),

    #[error("Invalid host config at index {index}: {reason}")]
    InvalidHostEntry { index: usize, reason: String },

    #[error(
        "Invalid cluster config: duplicate public address `{public_address}` used by hosts at indices {first_index} and {second_index}"
    )]
    DuplicatePublicAddress {
        public_address: String,
        first_index: usize,
        second_index: usize,
    },

    #[error(
        "Invalid cluster config: duplicate bind address `{bind_host}:{bind_port}` used by hosts at indices {first_index} and {second_index}"
    )]
    DuplicateBindAddress {
        bind_host: String,
        bind_port: u16,
        first_index: usize,
        second_index: usize,
    },

    #[error(
        "Invalid cluster config: duplicate database_url `{database_url}` used by hosts at indices {first_index} and {second_index}"
    )]
    DuplicateDatabaseUrl {
        database_url: String,
        first_index: usize,
        second_index: usize,
    },
}

#[derive(Clone, Debug)]
pub struct HostConfig {
    host: Host,
    pub database_url: String,
    pub bind_host: String,
    pub bind_port: u16,
    pub secure: bool,
    pub key_dir: PathBuf,
    /// The most members a group DM channel owned by this host may have.
    pub max_group_dm_members: usize,
    /// The most messages a page of a text channel on this host may have.
    pub max_message_page_limit: u32,
    /// Where uploads are received, and where the disk storage keeps files.
    pub asset_dir: PathBuf,
    pub asset_storage: StorageConfig,
    /// The largest file that users can upload, unless they have their own limit.
    pub max_asset_bytes: u64,
    /// The most that users can upload each day, unless they have their own limit.
    pub max_daily_upload_bytes: u64,
    /// Uploads that would leave less free space on the disk are refused.
    pub min_free_disk_bytes: u64,
    /// The only users who may use this host, if it is limited to some.
    pub allowed_users: Option<HashSet<UserRef>>,
    /// The origin that apps reach this host at, which also names it as an
    /// OAuth issuer.
    pub public_url: String,
    /// The page of a web client where users log in to connect an app.
    pub login_page: Url,
}

impl HostConfig {
    /// Reads the `[[hosts]]` entries of a config file. A file that still uses
    /// the old `[[servers]]` name is read the same way and rewritten to use
    /// `[[hosts]]`, so that support for the old name can be removed later.
    pub fn from_toml_file(path: &PathBuf) -> ConfigResult<Vec<Self>> {
        let file_contents = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::ReadConfigFile(path.clone(), e))?;
        let parsed: RootConfig =
            toml::from_str(&file_contents).map_err(|e| {
                // Displaying it would show the line, which may have a secret
                let start = e.span().map_or(0, |span| span.start);
                let line = file_contents[..start].matches('\n').count() + 1;
                ConfigError::ParseConfigFile(
                    path.clone(),
                    line,
                    e.message().into(),
                )
            })?;
        let raw_configs = match (parsed.hosts, parsed.servers) {
            (Some(_), Some(_)) => {
                return Err(ConfigError::HostsAndServers(path.clone()));
            }
            (Some(hosts), None) => hosts,
            (None, Some(servers)) => {
                migrate_servers_to_hosts(path, &file_contents);
                servers
            }
            (None, None) => Vec::new(),
        };
        if raw_configs.is_empty() {
            return Err(ConfigError::NoHosts(path.clone()));
        }
        let configs = raw_configs
            .into_iter()
            .enumerate()
            .map(|(index, raw)| raw.resolve(index))
            .collect::<ConfigResult<Vec<Self>>>()?;
        validate_unique_resources(&configs)?;
        Ok(configs)
    }

    /// This host, as resources and peers name it: with its port, unless it
    /// is the default port.
    pub fn public_host(&self) -> &Host {
        &self.host
    }

    /// A host at `localhost` on the default port, for tests.
    #[cfg(test)]
    pub fn for_test(database_url: String) -> Self {
        Self {
            host: Host::parse("localhost").unwrap(),
            database_url,
            bind_host: "127.0.0.1".into(),
            bind_port: 7000,
            secure: false,
            key_dir: PathBuf::new(),
            max_group_dm_members: DEFAULT_MAX_GROUP_DM_MEMBERS,
            max_message_page_limit: DEFAULT_MAX_MESSAGE_PAGE_LIMIT,
            asset_dir: PathBuf::new(),
            asset_storage: StorageConfig::default(),
            max_asset_bytes: DEFAULT_MAX_ASSET_BYTES,
            max_daily_upload_bytes: DEFAULT_MAX_DAILY_UPLOAD_BYTES,
            min_free_disk_bytes: DEFAULT_MIN_FREE_DISK_BYTES,
            allowed_users: None,
            public_url: "http://localhost:7000".into(),
            login_page: default_login_page(),
        }
    }

    /// A reference to a resource on this host.
    pub fn local_ref<Id>(&self, id: Id) -> ResourceRef<Id> {
        ResourceRef::new(self.host.clone(), id)
    }

    pub fn api_url(&self) -> String {
        self.host.api_url(self.secure)
    }

    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.bind_host, self.bind_port)
    }

    /// Whether this host connects with a peer, which it only does with the
    /// home hosts of users who may use it.
    pub fn allows_peer(&self, host: &Host) -> bool {
        self.allowed_users
            .as_ref()
            .is_none_or(|users| users.iter().any(|user| user.host == *host))
    }

    /// Whether a host is this host or a remote one.
    pub fn locality<'a>(&self, host: &'a Host) -> Locality<'a> {
        if *host == self.host {
            Locality::Local
        } else {
            Locality::Remote(host)
        }
    }

    /// Like [`Self::locality`], but no target host means this host.
    pub fn target_locality<'a>(&self, host: Option<&'a Host>) -> Locality<'a> {
        host.map_or(Locality::Local, |host| self.locality(host))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locality<'a> {
    Local,
    Remote(&'a Host),
}

impl Locality<'_> {
    pub fn is_local(self) -> bool {
        self == Self::Local
    }

    pub fn is_remote(self) -> bool {
        !self.is_local()
    }
}

#[derive(Deserialize, Debug)]
struct RootConfig {
    hosts: Option<Vec<RawHostConfig>>,
    /// The old name for `hosts`.
    servers: Option<Vec<RawHostConfig>>,
}

/// A config file with `[[hosts]]` instead of `[[servers]]`, or none if that
/// can't be read, since it wrote some of its tables in another way.
fn with_hosts_name(contents: &str) -> Option<String> {
    let renamed = contents
        .replace("[[servers]]", "[[hosts]]")
        .replace("[servers.", "[hosts.");
    let config: RootConfig = toml::from_str(&renamed).ok()?;
    config.servers.is_none().then_some(renamed)
}

/// Rewrites a config file that uses the old `[[servers]]` name to use
/// `[[hosts]]`, keeping everything else, such as comments, as written. The
/// old name still works for now, so failing to rewrite the file only warns.
fn migrate_servers_to_hosts(path: &Path, contents: &str) {
    let warn = |reason: &str| {
        log::warn!(
            "Couldn't rename [[servers]] to [[hosts]] in config file `{}`: \
             {reason}. Rename it by hand, since a later version will only \
             read [[hosts]].",
            path.display()
        );
    };
    let Some(migrated) = with_hosts_name(contents) else {
        warn("its tables are written in another way");
        return;
    };
    // Rewriting the file in place keeps its permissions, owner, and links.
    if let Err(error) = std::fs::write(path, migrated) {
        warn(&error.to_string());
        return;
    }
    log::info!(
        "Renamed [[servers]] to [[hosts]] in config file `{}`",
        path.display()
    );
}

#[derive(Deserialize, Debug)]
struct RawHostConfig {
    public_host: String,
    database_url: String,
    #[serde(default = "default_public_port")]
    public_port: u16,
    #[serde(default = "default_bind_host")]
    bind_host: String,
    bind_port: Option<u16>,
    #[serde(default = "default_secure")]
    secure: bool,
    key_dir: Option<PathBuf>,
    #[serde(default = "default_max_group_dm_members")]
    max_group_dm_members: usize,
    #[serde(default = "default_max_message_page_limit")]
    max_message_page_limit: u32,
    asset_dir: Option<PathBuf>,
    #[serde(default)]
    asset_storage: StorageConfig,
    #[serde(default = "default_max_asset_bytes")]
    max_asset_bytes: u64,
    #[serde(default = "default_max_daily_upload_bytes")]
    max_daily_upload_bytes: u64,
    #[serde(default = "default_min_free_disk_bytes")]
    min_free_disk_bytes: u64,
    allowed_users: Option<Vec<String>>,
    public_url: Option<Url>,
    #[serde(default = "default_login_page")]
    login_page: Url,
}

impl RawHostConfig {
    fn resolve(self, index: usize) -> ConfigResult<HostConfig> {
        let invalid =
            |reason: String| ConfigError::InvalidHostEntry { index, reason };
        let host = Host::parse(&format!(
            "{}:{}",
            self.public_host.trim(),
            self.public_port
        ))
        .map_err(|_| {
            invalid(
                "public_host must be a host name or IP address, with IPv6 \
                 in brackets, and without a scheme or port (set public_port)"
                    .into(),
            )
        })?;
        let database_url = self.database_url.trim().to_string();
        if database_url.is_empty() {
            return Err(ConfigError::InvalidHostEntry {
                index,
                reason: "database_url cannot be empty".to_string(),
            });
        }
        let bind_host = self.bind_host.trim().to_string();
        if bind_host.is_empty() {
            return Err(ConfigError::InvalidHostEntry {
                index,
                reason: "bind_host cannot be empty".to_string(),
            });
        }
        if self.max_group_dm_members < 2 {
            return Err(ConfigError::InvalidHostEntry {
                index,
                reason: "max_group_dm_members must be at least 2".to_string(),
            });
        }
        if self.max_message_page_limit < 1 {
            return Err(ConfigError::InvalidHostEntry {
                index,
                reason: "max_message_page_limit must be at least 1".to_string(),
            });
        }
        let public_url = self.public_url.unwrap_or_else(|| {
            Url::parse(&host.api_url(self.secure))
                .expect("hosts have valid API URLs")
        });
        // Without a path, or a port that is the scheme's default
        let public_origin = public_url.origin().ascii_serialization();
        let is_allowed_scheme = public_url.scheme() == "https"
            || !self.secure && public_url.scheme() == "http";
        if !is_allowed_scheme
            || public_url.as_str() != format!("{public_origin}/")
        {
            return Err(invalid(
                "public_url must be a URL without a path, using HTTPS unless \
                 the host isn't secure"
                    .into(),
            ));
        }
        let allowed_users = self
            .allowed_users
            .map(|users| {
                users
                    .iter()
                    .map(|user| {
                        parse_user(user).ok_or_else(|| {
                            invalid(format!(
                                "`{user}` in allowed_users isn't `name@host`"
                            ))
                        })
                    })
                    .collect::<ConfigResult<_>>()
            })
            .transpose()?;
        let bind_port = self.bind_port.unwrap_or(self.public_port);
        let key_dir = self
            .key_dir
            .unwrap_or_else(|| default_dir("keys", self.public_port));
        let asset_dir = self
            .asset_dir
            .unwrap_or_else(|| default_dir("assets", self.public_port));
        Ok(HostConfig {
            host,
            database_url,
            bind_host,
            bind_port,
            secure: self.secure,
            key_dir,
            max_group_dm_members: self.max_group_dm_members,
            max_message_page_limit: self.max_message_page_limit,
            asset_dir,
            asset_storage: self.asset_storage,
            max_asset_bytes: self.max_asset_bytes,
            max_daily_upload_bytes: self.max_daily_upload_bytes,
            min_free_disk_bytes: self.min_free_disk_bytes,
            allowed_users,
            public_url: public_origin,
            login_page: self.login_page,
        })
    }
}

fn parse_user(user: &str) -> Option<UserRef> {
    let (name, host) = user.trim().split_once('@')?;
    let name = validate_username(name).ok()?;
    let host = validate_host(host).ok()?;
    Some(UserRef::new(name, host))
}

fn default_public_port() -> u16 {
    DEFAULT_PORT
}

const DEFAULT_MAX_GROUP_DM_MEMBERS: usize = 1024;

fn default_max_group_dm_members() -> usize {
    DEFAULT_MAX_GROUP_DM_MEMBERS
}

const DEFAULT_MAX_MESSAGE_PAGE_LIMIT: u32 = 100;

fn default_max_message_page_limit() -> u32 {
    DEFAULT_MAX_MESSAGE_PAGE_LIMIT
}

const DEFAULT_MAX_ASSET_BYTES: u64 = 100 << 20;

fn default_max_asset_bytes() -> u64 {
    DEFAULT_MAX_ASSET_BYTES
}

const DEFAULT_MAX_DAILY_UPLOAD_BYTES: u64 = 1 << 30;

fn default_max_daily_upload_bytes() -> u64 {
    DEFAULT_MAX_DAILY_UPLOAD_BYTES
}

const DEFAULT_MIN_FREE_DISK_BYTES: u64 = 2 << 30;

fn default_min_free_disk_bytes() -> u64 {
    DEFAULT_MIN_FREE_DISK_BYTES
}

fn default_login_page() -> Url {
    Url::parse("https://app.runelink.chat/authorize")
        .expect("the default login page is a valid URL")
}

fn default_secure() -> bool {
    true
}

fn default_bind_host() -> String {
    "0.0.0.0".to_string()
}

fn default_dir(name: &str, port: u16) -> PathBuf {
    let mut path = dirs_next::home_dir().expect("failed to get home directory");
    path.extend([".local", "share", "runelink", name, &port.to_string()]);
    path
}

fn validate_unique_resources(configs: &[HostConfig]) -> ConfigResult<()> {
    let mut index_by_public_host = HashMap::<&Host, usize>::new();
    let mut index_by_bind_addr = HashMap::<String, usize>::new();
    let mut index_by_database_url = HashMap::<String, usize>::new();
    for (index, config) in configs.iter().enumerate() {
        if let Some(first_index) =
            index_by_public_host.insert(config.public_host(), index)
        {
            return Err(ConfigError::DuplicatePublicAddress {
                public_address: config.public_host().to_string(),
                first_index,
                second_index: index,
            });
        }
        let bind_addr = config.bind_addr();
        if let Some(first_index) =
            index_by_bind_addr.insert(bind_addr.clone(), index)
        {
            return Err(ConfigError::DuplicateBindAddress {
                bind_host: config.bind_host.clone(),
                bind_port: config.bind_port,
                first_index,
                second_index: index,
            });
        }
        if let Some(first_index) =
            index_by_database_url.insert(config.database_url.clone(), index)
        {
            return Err(ConfigError::DuplicateDatabaseUrl {
                database_url: config.database_url.clone(),
                first_index,
                second_index: index,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_files_stay_valid() {
        let old = r#"
            [[servers]]
            public_host = "example.com"
            database_url = "postgres://localhost/example"
            [servers.asset_storage]
            type = "disk"
        "#;
        assert_eq!(with_hosts_name(old), Some(old.replace("servers", "hosts")));
        for (written, other) in [
            ("[[servers]]", "[[ servers ]]"),
            ("[servers.asset_storage]", "[servers . asset_storage]"),
        ] {
            assert_eq!(with_hosts_name(&old.replace(written, other)), None);
        }
    }

    #[test]
    fn settings_of_storages_must_be_known() {
        assert!(toml::from_str::<StorageConfig>("type = \"disk\"").is_ok());
        let unknown = "type = \"disk\"\nmax_asset_bytes = 1";
        assert!(toml::from_str::<StorageConfig>(unknown).is_err());
    }

    #[test]
    fn public_urls_are_origins() {
        for (port, secure, public_url, expected) in [
            (7000, true, None, Some("https://a.com:7000")),
            (443, true, None, Some("https://a.com")),
            (80, false, None, Some("http://a.com")),
            (7000, true, Some("https://b.com"), Some("https://b.com")),
            (
                7000,
                true,
                Some("https://b.com:443/"),
                Some("https://b.com"),
            ),
            (7000, true, Some("https://b.com/a"), None),
            (7000, true, Some("http://b.com"), None),
            (7000, false, Some("http://b.com"), Some("http://b.com")),
        ] {
            let mut config = format!(
                "public_host = 'a.com'\npublic_port = {port}\n\
                 secure = {secure}\ndatabase_url = 'db'\nkey_dir = 'keys'\n"
            );
            if let Some(public_url) = public_url {
                config.push_str(&format!("public_url = '{public_url}'\n"));
            }
            let raw: RawHostConfig = toml::from_str(&config).unwrap();
            let config = raw.resolve(0).ok();
            assert_eq!(
                config.as_ref().map(|config| config.public_url.as_str()),
                expected
            );
        }
    }
}
