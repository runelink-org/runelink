use std::{
    env, error::Error, fs, net::TcpListener, os::unix::fs::DirBuilderExt,
    path::Path, path::PathBuf, process::Stdio, time::Duration,
};

use runelink_types::Host;
use sqlx::{
    AssertSqlSafe, ConnectOptions, Connection, PgConnection,
    postgres::{PgConnectOptions, PgSslMode},
};
use tokio::{
    net::TcpStream,
    process::{Child, Command},
    time,
};
use uuid::Uuid;

use crate::proxy::{self, Counter};

/// A `runelink-server` process that runs one host on a free loopback port,
/// with a new database behind a [`proxy`].
pub struct PerfHost {
    pub host: Host,
    pub counter: Counter,
    database: String,
    /// Holds the host's config, keys, and log.
    dir: PathBuf,
    binary: PathBuf,
    process: Option<Child>,
}

impl PerfHost {
    /// A host that hasn't started, so that `stop` cleans up a failed start.
    pub fn new() -> Result<Self, Box<dyn Error>> {
        // The port is free again once this listener drops
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let database = format!("runelink_perf_{}", Uuid::new_v4().simple());
        Ok(Self {
            host: Host::parse(&format!("127.0.0.1:{port}"))?,
            counter: Counter::default(),
            dir: env::temp_dir().join(&database),
            database,
            binary: PathBuf::new(),
            process: None,
        })
    }

    pub async fn start(
        &mut self,
        binary: &Path,
        latency: Duration,
    ) -> Result<(), Box<dyn Error>> {
        execute(postgres()?, format!("CREATE DATABASE {}", self.database))
            .await?;
        // Only for this user, since its config has the database's password
        fs::DirBuilder::new().mode(0o700).create(&self.dir)?;
        let postgres = postgres()?;
        let address = proxy::start(
            format!("{}:{}", postgres.get_host(), postgres.get_port()),
            latency,
            self.counter.clone(),
        )
        .await?;
        let database_url = postgres
            .host("127.0.0.1")
            .port(address.port())
            .database(&self.database)
            .to_url_lossy()
            .to_string();
        let port = self.host.as_str().rsplit(':').next().unwrap_or_default();
        fs::write(
            self.dir.join("config.toml"),
            format!(
                "[[hosts]]\n\
                 public_host = \"127.0.0.1\"\n\
                 public_port = {port}\n\
                 bind_host = \"127.0.0.1\"\n\
                 secure = false\n\
                 database_url = {database_url:?}\n\
                 key_dir = {:?}\n",
                self.dir.join("keys")
            ),
        )?;
        self.binary = binary.into();
        self.restart().await
    }

    /// Starts the host's process, again if it runs.
    pub async fn restart(&mut self) -> Result<(), Box<dyn Error>> {
        if let Some(mut process) = self.process.take() {
            process.kill().await?;
        }
        let process = Command::new(&self.binary)
            .env("RUNELINK_CONFIG", self.dir.join("config.toml"))
            .env("RUST_LOG", "error")
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let process = self.process.insert(process);
        // It listens once its migrations ran
        while TcpStream::connect(self.host.as_str()).await.is_err() {
            if let Some(status) = process.try_wait()? {
                return Err(format!("the host stopped: {status}").into());
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// Fills the database, before the host loads anything from it.
    pub async fn seed(&self, servers: u32) -> Result<(), Box<dyn Error>> {
        let sql = format!(
            "BEGIN; SET LOCAL perf.host = '{}'; \
             SET LOCAL perf.servers = {servers}; {} COMMIT; ANALYZE;",
            self.host,
            include_str!("seed.sql")
        );
        execute(postgres()?.database(&self.database), sql).await
    }

    /// How much CPU time the host's process has used.
    pub fn cpu_time(&self) -> Result<Duration, Box<dyn Error>> {
        let process = self.process.as_ref().and_then(Child::id);
        let process = process.ok_or("the host isn't running")?;
        // In nanoseconds for each thread, unlike `/proc/<pid>/stat`, which
        // has the whole process in hundredths of a second
        let mut nanoseconds = 0;
        for task in fs::read_dir(format!("/proc/{process}/task"))? {
            let stat = fs::read_to_string(task?.path().join("schedstat"))?;
            let time = stat.split(' ').next().unwrap_or_default();
            nanoseconds += time.parse::<u64>()?;
        }
        Ok(Duration::from_nanos(nanoseconds))
    }

    /// Stops the host and deletes its database.
    pub async fn stop(mut self) -> Result<(), Box<dyn Error>> {
        if let Some(mut process) = self.process.take() {
            process.kill().await?;
        }
        let _ = fs::remove_dir_all(&self.dir);
        let sql =
            format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.database);
        execute(postgres()?, sql).await
    }
}

/// The Postgres server that `DATABASE_URL` names, in the environment or
/// `runelink-server/.env`.
fn postgres() -> Result<PgConnectOptions, Box<dyn Error>> {
    let _ = dotenvy::from_path("runelink-server/.env");
    let url = env::var("DATABASE_URL").map_err(|_| "set DATABASE_URL")?;
    // The proxy reads what passes through it
    Ok(url
        .parse::<PgConnectOptions>()?
        .ssl_mode(PgSslMode::Disable))
}

async fn execute(
    postgres: PgConnectOptions,
    sql: String,
) -> Result<(), Box<dyn Error>> {
    let mut connection = PgConnection::connect_with(&postgres).await?;
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut connection)
        .await?;
    Ok(connection.close().await?)
}
