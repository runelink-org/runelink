use directories::ProjectDirs;
use reqwest::Client;
use runelink_client::{Error as ClientError, requests};
use runelink_types::{Host, UserRef};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::{fmt, mem};
use uuid::Uuid;

use crate::cli::input::{can_prompt, confirm};
use crate::error::CliError;

const CONFIG_FILENAME: &str = "config.json";

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct AppConfig {
    pub active_account: Option<UserRef>,
    pub default_server: Option<Uuid>,
    pub accounts: Vec<AccountConfig>,
    #[serde(default, deserialize_with = "deserialize_canonical_hosts")]
    pub hosts: HashMap<Host, HostConfig>,
    /// Hosts approved for HTTP by `--dangerously-allow-http` for this run
    #[serde(skip)]
    pub http_approved_hosts: Vec<Host>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AccountConfig {
    #[serde(flatten)]
    pub user_ref: UserRef,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct HostConfig {
    #[serde(default = "default_secure")]
    pub secure: bool,
    /// Explicit user approval, separate from automatically discovered transport.
    #[serde(default)]
    pub allow_insecure: bool,
}

impl fmt::Display for AccountConfig {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.user_ref)
    }
}

#[allow(dead_code)]
impl AppConfig {
    pub fn load() -> Result<Self, CliError> {
        load_data(&get_data_file_path(CONFIG_FILENAME)?)
    }

    /// Reloads the config, applies `change`, and saves it if that changed it.
    pub fn update(
        &mut self,
        change: impl FnOnce(&mut Self),
    ) -> Result<(), CliError> {
        let mut config =
            update_data(&get_data_file_path(CONFIG_FILENAME)?, change)?;
        config.http_approved_hosts = mem::take(&mut self.http_approved_hosts);
        *self = config;
        Ok(())
    }

    pub fn get_active_account(&self) -> Option<&AccountConfig> {
        self.active_account.as_ref().and_then(|user_ref| {
            self.accounts.iter().find(|ac| ac.user_ref == *user_ref)
        })
    }

    pub fn is_active(&self, user_ref: &UserRef) -> bool {
        self.active_account.as_ref() == Some(user_ref)
    }

    pub fn get_active_account_mut(&mut self) -> Option<&mut AccountConfig> {
        let user_ref = self.active_account.clone()?;
        self.accounts.iter_mut().find(|ac| ac.user_ref == user_ref)
    }

    pub fn get_account_config(
        &self,
        user_ref: UserRef,
    ) -> Option<&AccountConfig> {
        self.accounts.iter().find(|ac| ac.user_ref == user_ref)
    }

    pub fn get_account_config_mut(
        &mut self,
        user_ref: UserRef,
    ) -> Option<&mut AccountConfig> {
        self.accounts.iter_mut().find(|ac| ac.user_ref == user_ref)
    }

    pub fn get_or_create_account_config(
        &mut self,
        user_ref: UserRef,
    ) -> &mut AccountConfig {
        if let Some(idx) =
            self.accounts.iter().position(|ac| ac.user_ref == user_ref)
        {
            self.accounts[idx].user_ref = user_ref;
            &mut self.accounts[idx]
        } else {
            if self.accounts.is_empty() {
                self.active_account = Some(user_ref.clone());
            }
            self.accounts.push(AccountConfig { user_ref });
            self.accounts.last_mut().unwrap()
        }
    }

    pub fn host_config(&self, host: &Host) -> Option<HostConfig> {
        self.hosts.get(host).copied()
    }

    pub fn set_host_secure(&mut self, host: &Host, secure: bool) {
        let allow_insecure = self
            .host_config(host)
            .is_some_and(|config| config.allow_insecure);
        self.hosts.insert(
            host.clone(),
            HostConfig {
                secure,
                allow_insecure,
            },
        );
    }
}

pub trait TryGetHost {
    fn try_get_host(&self) -> Result<&Host, CliError>;
}

impl TryGetHost for Option<&AccountConfig> {
    fn try_get_host(&self) -> Result<&Host, CliError> {
        self.map(|ac| &ac.user_ref.host)
            .ok_or(CliError::MissingAccount)
    }
}

pub async fn resolve_api_url(
    client: &Client,
    config: &mut AppConfig,
    host: &Host,
) -> Result<String, CliError> {
    let mut transport_failed = false;
    for secure in [true, false] {
        let api_url = host.api_url(secure);
        match requests::ping(client, &api_url).await {
            Ok(_) => {
                if !secure
                    && !config
                        .host_config(host)
                        .is_some_and(|config| config.allow_insecure)
                {
                    if !config.http_approved_hosts.contains(host) {
                        confirm_insecure_host(host)?;
                    }
                    config.update(|config| {
                        config.hosts.insert(
                            host.clone(),
                            HostConfig {
                                secure: false,
                                allow_insecure: true,
                            },
                        );
                    })?;
                    return Ok(api_url);
                }
                let changed = config
                    .host_config(host)
                    .map(|host_config| host_config.secure != secure)
                    .unwrap_or(true);
                if changed {
                    config.update(|config| {
                        config.set_host_secure(host, secure)
                    })?;
                }
                return Ok(api_url);
            }
            Err(error) if is_transport_error(&error) => {
                log::debug!("Failed to reach `{api_url}`: {error:?}");
                transport_failed = true;
            }
            Err(error) => return Err(error.into()),
        }
    }

    Err(if transport_failed {
        CliError::HostUnreachable(host.clone())
    } else {
        CliError::ConfigError(format!(
            "Unable to resolve API URL for host `{host}`"
        ))
    })
}

fn confirm_insecure_host(host: &Host) -> Result<(), CliError> {
    if !can_prompt() {
        return Err(CliError::ConfigError(format!(
            "HTTP for `{host}` requires approval. Pass `--dangerously-allow-http {host}`, or run in a terminal without `--non-interactive` to confirm."
        )));
    }
    eprintln!(
        "A secure connection to `{host}` failed. HTTP is available, but passwords, tokens, and messages will be sent unencrypted."
    );
    if !confirm(&format!(
        "Allow HTTP for `{host}` and remember this choice?"
    ))? {
        return Err(CliError::Cancellation);
    }
    Ok(())
}

/// Saved hosts must already be canonical, so that spellings of one host can't
/// merge their HTTP approvals. Other spellings fail the config, which is then
/// backed up.
fn deserialize_canonical_hosts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<Host, HostConfig>, D::Error> {
    HashMap::<String, HostConfig>::deserialize(deserializer)?
        .into_iter()
        .map(|(key, config)| match Host::parse(&key) {
            Ok(host) if host.as_str() == key => Ok((host, config)),
            _ => Err(serde::de::Error::custom(format!(
                "saved host {key:?} isn't canonical"
            ))),
        })
        .collect()
}

fn default_secure() -> bool {
    true
}

fn is_transport_error(error: &ClientError) -> bool {
    match error {
        ClientError::Reqwest(error) => {
            error.is_connect() || error.is_timeout() || error.is_request()
        }
        ClientError::Status(_, _)
        | ClientError::Json(_)
        | ClientError::UnsupportedCapability(_)
        | ClientError::DuplicateMessage(_) => false,
    }
}

pub fn get_data_dir() -> Result<PathBuf, CliError> {
    if let Some(proj_dirs) = ProjectDirs::from("com", "RuneLink", "RuneLink") {
        let data_dir = proj_dirs.data_dir();
        fs::create_dir_all(data_dir)?;
        #[cfg(unix)]
        restrict_dir(data_dir);
        Ok(data_dir.to_path_buf())
    } else {
        Err(CliError::ConfigError(
            "Could not determine home directory or project directories.".into(),
        ))
    }
}

pub fn get_data_file_path(filename: &str) -> Result<PathBuf, CliError> {
    Ok(get_data_dir()?.join(filename))
}

pub fn load_data<T>(file_path: &Path) -> Result<T, CliError>
where
    T: for<'de> Deserialize<'de> + Default,
{
    // Saves replace the file, so it is never read while partly written.
    if let Ok(data) = read_data(file_path)? {
        return Ok(data);
    }
    let _lock = lock_data(file_path)?;
    load_locked(file_path)
}

/// Reloads the data, applies `change`, and saves it if that changed it, without
/// losing changes that other commands make at the same time.
pub fn update_data<T>(
    file_path: &Path,
    change: impl FnOnce(&mut T),
) -> Result<T, CliError>
where
    T: Serialize + for<'de> Deserialize<'de> + Default + Clone + PartialEq,
{
    let _lock = lock_data(file_path)?;
    let mut data: T = load_locked(file_path)?;
    let saved = data.clone();
    change(&mut data);
    if data != saved {
        // If it is a symlink, replace the file it links to
        let file_path = fs::canonicalize(file_path)
            .unwrap_or_else(|_| file_path.to_path_buf());
        // The lock keeps other commands from using the same temporary file
        let temp_path = file_path.with_extension("json.tmp");
        let mut file = open_private(&temp_path)?;
        file.set_len(0)?;
        file.write_all(&serde_json::to_vec_pretty(&data)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp_path, file_path)?;
    }
    Ok(data)
}

/// Keeps other commands from saving the data, or moving it to a backup, until
/// the returned file is dropped. Don't hold it during requests or prompts.
fn lock_data(file_path: &Path) -> Result<File, CliError> {
    let file = open_private(&file_path.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

/// Opens a file for writing, creating it so that only its owner can access it.
fn open_private(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Keeps other users out of the data directory, as older versions let them read
/// the files in it. Errors are ignored, since the data may still be usable.
#[cfg(unix)]
fn restrict_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = fs::metadata(dir) {
        // Without making a read-only directory writable
        let mode = metadata.permissions().mode() & 0o700;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }
}

/// Reads the saved data, or the default if there is none. The inner error is
/// for data that can't be parsed.
fn read_data<T>(file_path: &Path) -> Result<serde_json::Result<T>, CliError>
where
    T: for<'de> Deserialize<'de> + Default,
{
    let data = match fs::read(file_path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        result => result?,
    };
    if data.iter().all(u8::is_ascii_whitespace) {
        return Ok(Ok(T::default()));
    }
    Ok(serde_json::from_slice(&data))
}

fn load_locked<T>(file_path: &Path) -> Result<T, CliError>
where
    T: for<'de> Deserialize<'de> + Default,
{
    match read_data(file_path)? {
        Ok(data) => Ok(data),
        // Such as one saved by an older version, which isn't migrated
        Err(error) => {
            // Without replacing an earlier backup
            let mut backup_path = file_path.with_extension("json.bak");
            let mut index = 1;
            while backup_path.exists() {
                backup_path =
                    file_path.with_extension(format!("json.bak.{index}"));
                index += 1;
            }
            fs::rename(file_path, &backup_path)?;
            eprintln!(
                "Couldn't read {} ({error}), so it was moved to {} and a new one will be created.",
                file_path.display(),
                backup_path.display()
            );
            Ok(T::default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_path() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rune-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir.join("data.json")
    }

    #[test]
    fn simultaneous_updates_are_all_saved() {
        let path = temp_data_path();
        std::thread::scope(|scope| {
            for i in 0..20 {
                let path = &path;
                scope.spawn(move || {
                    update_data(path, |data: &mut Vec<i32>| data.push(i))
                        .unwrap();
                });
            }
        });
        let mut data: Vec<i32> = load_data(&path).unwrap();
        data.sort();
        assert_eq!(data, (0..20).collect::<Vec<_>>());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn data_is_private_and_saved_through_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let link = temp_data_path();
        let dir = link.parent().unwrap();
        let target = dir.join("target.json");
        fs::write(&target, "[1]").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
            .unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();

        restrict_dir(dir);
        update_data(&link, |data: &mut Vec<i32>| data.push(2)).unwrap();

        assert!(link.is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"[\n  1,\n  2\n]");
        for (path, mode) in [(dir, 0o700), (&target, 0o600)] {
            let permissions = fs::metadata(path).unwrap().permissions();
            assert_eq!(permissions.mode() & 0o777, mode);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn discovered_http_is_not_approval() {
        let config: AppConfig = serde_json::from_str(
            r#"{"accounts":[],"hosts":{"localhost":{"secure":false}}}"#,
        )
        .unwrap();
        let host = Host::parse("localhost").unwrap();
        assert!(!config.host_config(&host).unwrap().allow_insecure);
    }

    #[test]
    fn saved_hosts_must_be_canonical() {
        // Otherwise two spellings of a host could merge their HTTP approvals.
        let config = serde_json::from_str::<AppConfig>(
            r#"{"accounts":[],"hosts":{"localhost:7000":{"secure":false,"allow_insecure":true}}}"#,
        );
        assert!(config.is_err());
    }

    #[test]
    fn approval_is_per_host_and_survives_secure_discovery() {
        let mut config: AppConfig = serde_json::from_str(
            r#"{"accounts":[],"hosts":{"localhost":{"secure":false,"allow_insecure":true}}}"#,
        )
        .unwrap();
        let localhost = Host::parse("localhost").unwrap();
        assert!(config.host_config(&localhost).unwrap().allow_insecure);
        let other_port = Host::parse("localhost:7001").unwrap();
        assert!(config.host_config(&other_port).is_none());
        config.set_host_secure(&localhost, true);
        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap())
                .unwrap();
        let host = restored.host_config(&localhost).unwrap();
        assert!(host.secure && host.allow_insecure);
    }
}
