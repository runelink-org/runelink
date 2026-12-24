//! A proxy between a host and Postgres that delays replies, as a remote
//! database would, and counts what the host sends.

use std::{
    collections::{BTreeMap, HashMap},
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    time::{Instant, sleep_until},
};

#[derive(Clone, Default)]
pub struct Counts {
    /// Connections the host opened
    pub connections: u32,
    /// Times the host waited on the database: statements, pings of pooled
    /// connections, and preparing statements new to a connection
    pub round_trips: u32,
    /// How often each statement ran
    pub statements: BTreeMap<String, u32>,
}

impl Counts {
    pub fn add(&mut self, other: Self) {
        self.connections += other.connections;
        self.round_trips += other.round_trips;
        for (statement, count) in other.statements {
            *self.statements.entry(statement).or_default() += count;
        }
    }
}

#[derive(Clone, Default)]
pub struct Counter(Arc<Mutex<Counts>>);

impl Counter {
    pub fn round_trips(&self) -> u32 {
        self.0.lock().unwrap().round_trips
    }

    /// The counts since they were last taken.
    pub fn take(&self) -> Counts {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

/// Starts a proxy to `database`, returning its address.
pub async fn start(
    database: String,
    latency: Duration,
    counter: Counter,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((host, _)) = listener.accept().await {
            let Ok(postgres) = TcpStream::connect(&database).await else {
                continue;
            };
            let _ = host.set_nodelay(true);
            let _ = postgres.set_nodelay(true);
            let (from_host, to_host) = host.into_split();
            let (from_postgres, to_postgres) = postgres.into_split();
            tokio::spawn(count(from_host, to_postgres, counter.clone()));
            tokio::spawn(delay(from_postgres, to_host, latency));
        }
    });
    Ok(address)
}

/// Passes on what Postgres sends, each part `latency` later.
async fn delay(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    latency: Duration,
) {
    let (sender, mut receiver) =
        mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((at, bytes)) = receiver.recv().await {
            sleep_until(at).await;
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(length @ 1..) = from.read(&mut buffer).await {
        let part = (Instant::now() + latency, buffer[..length].to_vec());
        if sender.send(part).is_err() {
            break;
        }
    }
}

/// Passes on what the host sends, counting it.
async fn count(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    counter: Counter,
) -> io::Result<()> {
    // The startup message is the only one without a type
    let length = from.read_u32().await?;
    to.write_u32(length).await?;
    tokio::io::copy(&mut (&mut from).take(u64::from(length) - 4), &mut to)
        .await?;

    counter.0.lock().unwrap().connections += 1;
    let mut prepared = HashMap::new();
    let mut bound = String::new();
    loop {
        let kind = from.read_u8().await?;
        let length = from.read_u32().await?;
        let mut body = vec![0; length as usize - 4];
        from.read_exact(&mut body).await?;
        let mut strings = body
            .split(|byte| *byte == 0)
            .map(|string| String::from_utf8_lossy(string).into_owned());
        let mut string = || strings.next().unwrap_or_default();
        {
            let mut counts = counter.0.lock().unwrap();
            let mut ran = |statement: &str| {
                // On one line, without comments
                let statement = statement
                    .lines()
                    .map(|line| line.split("--").next().unwrap_or_default())
                    .flat_map(str::split_whitespace)
                    .collect::<Vec<_>>()
                    .join(" ");
                *counts.statements.entry(statement).or_default() += 1;
            };
            match kind {
                // Parse: the statement's name, then its SQL
                b'P' => {
                    prepared.insert(string(), string());
                }
                // Bind: the portal's name, then the statement's
                b'B' => {
                    string();
                    bound =
                        prepared.get(&string()).cloned().unwrap_or_default();
                }
                b'E' => ran(&bound),
                // A simple query, which syncs by itself
                b'Q' => {
                    ran(&string());
                    counts.round_trips += 1;
                }
                b'S' => counts.round_trips += 1,
                _ => {}
            }
        }
        let mut message = vec![kind];
        message.extend(length.to_be_bytes());
        message.extend(body);
        to.write_all(&message).await?;
    }
}
