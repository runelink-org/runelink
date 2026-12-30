use std::{
    fs::{self, File},
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::Duration,
};

use reqwest::Url;
use runelink_client::requests;
use runelink_types::{Host, UserRef};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::{runtime::Runtime, time};
use uuid::Uuid;

use crate::TIMEOUT;

pub const MAX_ASSET_BYTES: u64 = 60_000;
pub const MAX_DAILY_UPLOAD_BYTES: u64 = 100_000;

/// A `runelink-server` process that runs one host on a free loopback port,
/// with a new database. Dropping it, even in a panic, stops the process and
/// deletes the database.
pub struct TestHost {
    pub host: Host,
    database: String,
    /// Holds the host's config, keys, and log.
    dir: PathBuf,
    process: Option<Child>,
}

impl TestHost {
    pub async fn start() -> Self {
        Self::start_with(|_| String::new()).await
    }

    /// Starts a host that only these users may use, given its name.
    pub async fn start_limited(
        allowed_users: impl FnOnce(&Host) -> Vec<UserRef>,
    ) -> Self {
        Self::start_with(|host| {
            let users = allowed_users(host)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            format!("allowed_users = {users:?}\n")
        })
        .await
    }

    /// Starts a host with more settings, given its name.
    async fn start_with(settings: impl FnOnce(&Host) -> String) -> Self {
        // The port is free again once this listener drops
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .unwrap()
            .port();
        let database = format!("runelink_e2e_{}", Uuid::new_v4().simple());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&database);
        // Created first, so that it cleans up if anything below panics
        let mut host = Self {
            host: Host::parse(&format!("127.0.0.1:{port}")).unwrap(),
            database,
            dir,
            process: None,
        };
        let sql = format!("CREATE DATABASE {}", host.database);
        execute(&postgres_url(), sql).await;
        fs::create_dir_all(&host.dir).unwrap();
        let database_url = host.database_url();
        let database_url = database_url.as_str();
        let key_dir = host.dir.join("keys");
        let asset_dir = host.asset_dir();
        let settings = settings(&host.host);
        fs::write(
            host.dir.join("config.toml"),
            format!(
                "[[hosts]]\n\
                 public_host = \"127.0.0.1\"\n\
                 public_port = {port}\n\
                 bind_host = \"127.0.0.1\"\n\
                 secure = false\n\
                 database_url = {database_url:?}\n\
                 key_dir = {key_dir:?}\n\
                 asset_dir = {asset_dir:?}\n\
                 max_asset_bytes = {MAX_ASSET_BYTES}\n\
                 max_daily_upload_bytes = {MAX_DAILY_UPLOAD_BYTES}\n\
                 min_free_disk_bytes = 0\n\
                 {settings}"
            ),
        )
        .unwrap();
        host.run().await;
        host
    }

    fn database_url(&self) -> Url {
        let mut url = postgres_url();
        url.set_path(&self.database);
        url
    }

    /// Changes the host's database, for what users can't do or wait for.
    pub async fn execute(&self, sql: &str) {
        execute(&self.database_url(), sql.into()).await;
    }

    /// Where the host stores files.
    pub fn asset_dir(&self) -> PathBuf {
        self.dir.join("assets")
    }

    /// Adds to the host's config, for when it runs again.
    pub fn add_config(&self, config: &str) {
        let mut file = File::options()
            .append(true)
            .open(self.dir.join("config.toml"))
            .unwrap();
        file.write_all(config.as_bytes()).unwrap();
    }

    /// Runs the host's process, again if it was killed, until it is ready.
    pub async fn run(&mut self) {
        assert!(self.process.is_none(), "the host is already running");
        let log = File::options()
            .create(true)
            .append(true)
            .open(self.dir.join("log"))
            .unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_runelink-server"))
            .env("RUNELINK_CONFIG", self.dir.join("config.toml"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let process = self.process.insert(process);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let api_url = self.host.api_url(false);
        time::timeout(TIMEOUT, async {
            while requests::ping(&client, &api_url).await.is_err() {
                if let Some(status) = process.try_wait().unwrap() {
                    panic!("the host stopped while starting: {status}");
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the host didn't start in time");
    }

    /// Runs the host again with another config, given the one it has.
    pub async fn restart_with(
        &mut self,
        change: impl FnOnce(String) -> String,
    ) {
        self.kill();
        let path = self.dir.join("config.toml");
        let config = fs::read_to_string(&path).unwrap();
        fs::write(path, change(config)).unwrap();
        self.run().await;
    }

    /// Connects to the host's database.
    pub async fn connect_database(&self) -> PgConnection {
        PgConnection::connect(self.database_url().as_str())
            .await
            .unwrap()
    }

    /// Stops the process at once, as a crash would.
    pub fn kill(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.kill().unwrap();
            process.wait().unwrap();
        }
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        self.kill();
        if thread::panicking() {
            let log = fs::read_to_string(self.dir.join("log"));
            eprintln!("Log of {}:\n{}", self.host, log.unwrap_or_default());
        }
        let _ = fs::remove_dir_all(&self.dir);
        let sql =
            format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.database);
        // The test's own runtime can't be blocked on here
        let dropped = thread::spawn(|| {
            let url = postgres_url();
            Runtime::new().unwrap().block_on(execute(&url, sql));
        })
        .join();
        // A second panic would abort before other hosts clean up
        if !thread::panicking() {
            dropped.expect("the test database should be dropped");
        }
    }
}

/// The Postgres server that `DATABASE_URL` names, in the environment or
/// `runelink-server/.env`.
fn postgres_url() -> Url {
    dotenvy::var("DATABASE_URL")
        .expect("set DATABASE_URL to a Postgres server for the test databases")
        .parse()
        .expect("DATABASE_URL should be a URL")
}

async fn execute(database_url: &Url, sql: String) {
    time::timeout(TIMEOUT, async {
        let mut connection = PgConnection::connect(database_url.as_str())
            .await
            .expect("end-to-end tests need the Postgres at DATABASE_URL");
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut connection)
            .await
            .unwrap();
    })
    .await
    .expect("Postgres didn't respond in time");
}
