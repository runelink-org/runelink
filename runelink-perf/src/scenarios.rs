use std::{
    error::Error,
    time::{Duration, Instant},
};

use futures_util::future::try_join_all;
use runelink_types::{
    ClientWsReply, ClientWsRequest, Message, MessagePageCursor,
    MessagePagePosition, MessagePageQuery, MessageUpdate, NewServerMembership,
    ServerRef, ServerWithChannels, TextChannelRef,
};
use tokio::time::sleep;

use crate::{
    client::{Client, request},
    host::PerfHost,
    proxy::Counts,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// How often each operation runs, after a few that warm up the host. Slow ones
/// run less often, to stay within about `MAX_TIME`.
const RUNS: usize = 30;
const MIN_RUNS: usize = 5;
const WARMUP_RUNS: usize = 3;
const MAX_TIME: Duration = Duration::from_secs(3);
/// How many operations run at once where that is measured.
const CONCURRENT: usize = 16;

/// An operation's measurements, all of the home host's database.
pub struct Measurement {
    pub name: &'static str,
    /// How long each run took, sorted.
    pub times: Vec<Duration>,
    pub elapsed: Duration,
    pub counts: Counts,
}

impl Measurement {
    /// In milliseconds.
    pub fn percentile(&self, percent: usize) -> f64 {
        let index = (self.times.len() - 1) * percent / 100;
        self.times[index].as_secs_f64() * 1000.0
    }

    pub fn per_operation(&self, count: u32) -> f64 {
        f64::from(count) / self.times.len() as f64
    }
}

/// Measures alice connecting to a host that just started, so with nothing in
/// memory and hardly any database connections, and loading everything.
async fn first_load(
    home: &mut PerfHost,
    only: &str,
) -> Result<Option<Measurement>> {
    let name = "Connect and load 50 servers after a restart";
    if !name.contains(only) {
        return Ok(None);
    }
    let (_, access_token) = Client::log_in(&home.host, "alice").await?;
    let mut times = Vec::new();
    let mut counts = Counts::default();
    for _ in 0..MIN_RUNS {
        home.restart().await?;
        settle(home).await;
        let started = Instant::now();
        let alice = Client::connect(&home.host, "alice", &access_token).await?;
        load_everything(&alice).await?;
        times.push(started.elapsed());
        counts.add(settle(home).await);
    }
    times.sort();
    Ok(Some(Measurement {
        name,
        elapsed: times.iter().sum(),
        times,
        counts,
    }))
}

/// Measures every operation, with hosts that were just seeded.
pub async fn measure(
    home: &mut PerfHost,
    peer: &PerfHost,
    only: &str,
) -> Result<Vec<Measurement>> {
    let first = first_load(home, only).await?;
    let mut recorder = Recorder {
        home,
        only,
        all: Vec::from_iter(first),
    };
    let home = &recorder.home.host.clone();

    let (alice, access_token) = &Client::log_in(home, "alice").await?;
    // Members of the big server who are online too
    let mut others = Vec::new();
    for n in 1..=30 {
        others.push(Client::log_in(home, &format!("user{n}")).await?.0);
    }
    let memberships = memberships(alice).await?;
    let (_, server_ref) = memberships
        .into_iter()
        .find(|(title, _)| title == "Server 1")
        .ok_or("a seeded server is missing")?;
    // It has 2000 members, and its first channel has 100,000 messages
    let big_server = server_with_channels(alice, server_ref.clone()).await?;
    let long_channel = text_channel(&big_server, 0)?;

    let mut peer_server_ref = server_ref.clone();
    peer_server_ref.host = peer.host.clone();
    let new_membership = NewServerMembership {
        user_ref: alice.user_ref.clone(),
        server_ref: peer_server_ref.clone(),
        invite_code: None,
    };
    request!(
        alice,
        ClientWsRequest::MembershipsCreate { new_membership },
        ClientWsReply::MembershipsCreate(_) => ()
    );
    let peer_server = server_with_channels(alice, peer_server_ref).await?;
    let peer_channel = text_channel(&peer_server, 0)?;

    let connect = async |_| {
        Client::connect(home, "alice", access_token).await?;
        Ok(())
    };
    recorder.each("Connect", connect).await?;

    let load = async |_| load_everything(alice).await;
    recorder.each("Load 51 servers", load).await?;

    let open_server = async |_| {
        let server_ref = server_ref.clone();
        open_server(alice, server_ref.clone()).await?;
        request!(
            alice,
            ClientWsRequest::MembershipsGetMembersByServer { server_ref },
            ClientWsReply::MembershipsGetMembersByServer(_) => Ok(())
        )
    };
    let name = "Open a server with 2000 members";
    recorder.each(name, open_server).await?;

    let open = async |_| {
        page(alice, &long_channel, None).await?;
        Ok(())
    };
    recorder.each("Open a channel", open).await?;

    let latest = page(alice, &long_channel, None).await?;
    let oldest = latest.last().ok_or("a channel is empty")?.id;
    let cursor = Some(MessagePageCursor::Before(MessagePagePosition::Message(
        oldest,
    )));
    let scroll = async |_| {
        page(alice, &long_channel, cursor).await?;
        Ok(())
    };
    recorder.each("Load older messages", scroll).await?;

    let send = async |_| {
        alice.send(&long_channel).await?;
        Ok(())
    };
    recorder.each("Send a message", send).await?;

    let mut messages = Vec::new();
    for _ in 0..WARMUP_RUNS + RUNS {
        messages.push(others[0].send(&long_channel).await?);
    }
    let mark_read = async |run: usize| {
        let message_ref = messages[run].to_ref();
        request!(
            alice,
            ClientWsRequest::ReadPositionsSet { message_ref },
            ClientWsReply::ReadPositionsSet(_) => Ok(())
        )
    };
    recorder.each("Mark a channel read", mark_read).await?;

    let author = &others[0];
    let edit = async |run: usize| {
        let message: &Message = &messages[run];
        let request = ClientWsRequest::MessagesUpdate {
            message_ref: message.to_ref(),
            message_update: MessageUpdate {
                body: Some("Edited".into()),
                metadata: None,
                attachments: None,
                expected_updated_at: message.updated_at,
            },
        };
        request!(
            author,
            request,
            ClientWsReply::MessagesUpdate(_) => Ok(())
        )
    };
    recorder.each("Edit a message", edit).await?;

    let open = async |_| {
        page(alice, &peer_channel, None).await?;
        Ok(())
    };
    recorder.each("Open a peer's channel", open).await?;

    let send = async |_| {
        alice.send(&peer_channel).await?;
        Ok(())
    };
    recorder.each("Send to a peer's channel", send).await?;

    let send_to_one = async |_: usize| {
        alice.send(&long_channel).await?;
        Ok(())
    };
    let name = "Send to 1 channel, 16 at once";
    recorder.concurrently(name, send_to_one).await?;

    let send_to_many = async |worker: usize| {
        let channel = text_channel(&big_server, worker)?;
        alice.send(&channel).await?;
        Ok(())
    };
    let name = "Send to 16 channels, 16 at once";
    recorder.concurrently(name, send_to_many).await?;
    Ok(recorder.all)
}

/// Measures operations whose names contain `only`.
struct Recorder<'a> {
    home: &'a PerfHost,
    only: &'a str,
    all: Vec<Measurement>,
}

impl Recorder<'_> {
    /// Measures an operation, which gets the number of its run, one run at a
    /// time.
    async fn each(
        &mut self,
        name: &'static str,
        mut operation: impl AsyncFnMut(usize) -> Result<()>,
    ) -> Result<()> {
        if !name.contains(self.only) {
            return Ok(());
        }
        for run in 0..WARMUP_RUNS {
            operation(run).await?;
        }
        settle(self.home).await;
        let started = Instant::now();
        let mut times = Vec::new();
        for run in WARMUP_RUNS..WARMUP_RUNS + RUNS {
            if times.len() >= MIN_RUNS && started.elapsed() > MAX_TIME {
                break;
            }
            let started = Instant::now();
            operation(run).await?;
            times.push(started.elapsed());
        }
        self.record(name, times, started.elapsed()).await;
        Ok(())
    }

    /// Measures an operation, which gets the number of its worker, with
    /// several workers running it at once.
    async fn concurrently(
        &mut self,
        name: &'static str,
        operation: impl AsyncFn(usize) -> Result<()>,
    ) -> Result<()> {
        if !name.contains(self.only) {
            return Ok(());
        }
        let work = async |runs: usize| {
            let workers = (0..CONCURRENT).map(async |worker| {
                let mut times = Vec::new();
                for _ in 0..runs {
                    let started = Instant::now();
                    operation(worker).await?;
                    times.push(started.elapsed());
                }
                Ok::<_, Box<dyn Error>>(times)
            });
            try_join_all(workers).await
        };
        work(WARMUP_RUNS).await?;
        settle(self.home).await;
        let started = Instant::now();
        let times = work(MIN_RUNS).await?.concat();
        self.record(name, times, started.elapsed()).await;
        Ok(())
    }

    async fn record(
        &mut self,
        name: &'static str,
        mut times: Vec<Duration>,
        elapsed: Duration,
    ) {
        times.sort();
        let counts = settle(self.home).await;
        self.all.push(Measurement {
            name,
            times,
            elapsed,
            counts,
        });
    }
}

/// Waits for work that continues after replies, returning the counts since the
/// last call.
async fn settle(home: &PerfHost) -> Counts {
    let mut before = None;
    while before != Some(home.counter.round_trips()) {
        before = Some(home.counter.round_trips());
        sleep(Duration::from_millis(200)).await;
    }
    home.counter.take()
}

/// The titles and refs of the servers a user is in.
async fn memberships(client: &Client) -> Result<Vec<(String, ServerRef)>> {
    let user_ref = client.user_ref.clone();
    request!(
        client,
        ClientWsRequest::MembershipsGetByUser { user_ref },
        ClientWsReply::MembershipsGetByUser(memberships) => Ok(memberships
            .into_iter()
            .map(|membership| {
                (membership.server.title.clone(), membership.server.to_ref())
            })
            .collect())
    )
}

async fn server_with_channels(
    client: &Client,
    server_ref: ServerRef,
) -> Result<ServerWithChannels> {
    request!(
        client,
        ClientWsRequest::ServersGetWithChannels { server_ref },
        ClientWsReply::ServersGetWithChannels(server) => Ok(server)
    )
}

/// Loads a server's channels and threads as the web client does.
async fn open_server(client: &Client, server_ref: ServerRef) -> Result<()> {
    server_with_channels(client, server_ref.clone()).await?;
    request!(
        client,
        ClientWsRequest::ThreadsGetByServer { server_ref },
        ClientWsReply::ThreadsGetByServer(_) => Ok(())
    )
}

/// Loads what the web client does once it connects.
async fn load_everything(client: &Client) -> Result<()> {
    let user_ref = client.user_ref.clone();
    let read_positions = async {
        request!(
            client,
            ClientWsRequest::ReadPositionsGetAll,
            ClientWsReply::ReadPositionsGetAll(_) => Result::Ok(())
        )
    };
    let dms = async {
        request!(
            client,
            ClientWsRequest::DmMembershipsGetByUser { user_ref },
            ClientWsReply::DmMembershipsGetByUser(_) => Result::Ok(())
        )
    };
    let servers = async {
        let memberships = memberships(client).await?;
        let servers = memberships
            .into_iter()
            .map(|(_, server_ref)| open_server(client, server_ref));
        try_join_all(servers).await?;
        Result::Ok(())
    };
    tokio::try_join!(read_positions, dms, servers)?;
    Ok(())
}

/// A page of a channel's messages, newest first.
async fn page(
    client: &Client,
    text_channel_ref: &TextChannelRef,
    cursor: Option<MessagePageCursor>,
) -> Result<Vec<Message>> {
    let request = ClientWsRequest::MessagesGetByTextChannel {
        text_channel_ref: text_channel_ref.clone(),
        page: MessagePageQuery {
            cursor,
            limit: None,
        },
    };
    request!(
        client,
        request,
        ClientWsReply::MessagesGetByTextChannel(page) => Ok(page.messages)
    )
}

fn text_channel(
    server: &ServerWithChannels,
    index: usize,
) -> Result<TextChannelRef> {
    let channel = server
        .channels
        .get(index)
        .and_then(|c| c.text_channel_ref());
    channel.ok_or_else(|| "a seeded channel is missing".into())
}
