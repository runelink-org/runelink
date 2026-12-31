//! The SFU's process: it moves packets between its sockets and the
//! [`Forwarder`], and messages between that and its host.

use std::{
    collections::HashMap,
    error::Error,
    io::{self, BufRead},
    net::{IpAddr, SocketAddr},
    thread,
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use runelink_types::call::SfuId;
use str0m::net::{Protocol, Transmit};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream, UdpSocket,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    task::JoinSet,
    time::{self, MissedTickBehavior},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

use super::{
    forwarder::Forwarder,
    protocol::{HostToSfu, SfuConfig, SfuToHost},
};

/// The largest packet, which is what networks carry
const MAX_PACKET_BYTES: usize = 1500;
/// The packets that may wait to be sent over a TCP connection, after which
/// more are dropped, as they would be over UDP
const MAX_QUEUED_PACKETS: usize = 128;
/// Well below the 1024 files that systems commonly let a process open
const MAX_TCP_CONNECTIONS: usize = 512;
/// Lower, so that one network can't use up all of them
const MAX_TCP_CONNECTIONS_PER_NETWORK: usize = 64;
/// How long a TCP connection may send nothing that belongs to a participant,
/// at first and later.
const TCP_START_TIMEOUT: Duration = Duration::from_secs(5);
const TCP_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs until the host stops or closes the connection. What it was started
/// with is read from stdin, which the host then keeps open while it runs.
pub async fn run() -> Result<(), Box<dyn Error>> {
    str0m::crypto::from_feature_flags().install_process_default();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let config: SfuConfig = serde_json::from_str(&line)
        .map_err(|_| "This is started by a host, not by hand")?;
    // Closed when the host stops, even if it was killed. A thread notices
    // that whatever else happens here.
    thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        std::process::exit(0);
    });

    let udp = UdpSocket::bind(config.bind_addr).await?;
    let listener = TcpListener::bind(config.bind_addr).await?;
    let mut request = config.url.into_client_request()?;
    let authorization = format!("Bearer {}", config.secret).parse()?;
    request.headers_mut().insert("authorization", authorization);
    let (socket, _) = tokio_tungstenite::connect_async(request).await?;
    let (mut to_host, mut from_host) = socket.split();

    let sfu_id = SfuId::new();
    let mut forwarder = Forwarder::new(sfu_id, config.public_addr);
    forwarder.messages.push(SfuToHost::Hello { sfu_id });
    let (tcp_events, mut tcp_received) = mpsc::channel(1024);
    let mut sockets = Sockets {
        is_ipv6: config.bind_addr.is_ipv6(),
        udp,
        tcp: HashMap::new(),
        events: tcp_events,
    };
    let mut buffer = vec![0; MAX_PACKET_BYTES];
    let mut housekeeping = time::interval(Duration::from_secs(1));
    housekeeping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut accept_at = time::Instant::now();
    loop {
        for packet in forwarder.packets.drain(..) {
            sockets.send(packet);
        }
        for message in forwarder.messages.drain(..) {
            let json = serde_json::to_string(&message)?;
            to_host.send(Message::text(json)).await?;
        }
        let timeout = forwarder
            .timeout()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(1));
        tokio::select! {
            message = from_host.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let message = serde_json::from_str::<HostToSfu>(&text)?;
                    forwarder.host_message(message, Instant::now());
                }
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error.into()),
            },
            result = sockets.udp.recv_from(&mut buffer) => {
                // Some systems report errors of packets that were sent
                if let Ok((length, source)) = result {
                    forwarder.packet(
                        Protocol::Udp,
                        canonical(source),
                        &buffer[..length],
                        Instant::now(),
                    );
                }
            }
            Some((source, packet)) = tcp_received.recv() => {
                match packet {
                    Some(packet) => {
                        let known = forwarder.packet(
                            Protocol::Tcp,
                            source,
                            &packet,
                            Instant::now(),
                        );
                        if known && let Some(tcp) = sockets.tcp.get_mut(&source)
                        {
                            tcp.expires_at = Instant::now() + TCP_TIMEOUT;
                        }
                    }
                    None => {
                        sockets.tcp.remove(&source);
                    }
                }
            }
            result = async {
                time::sleep_until(accept_at).await;
                listener.accept().await
            } => match result {
                Ok((stream, source)) => sockets.open(stream, canonical(source)),
                // Such as too many open files, which would fail again at once
                Err(error) => {
                    log::warn!("Failed accepting a TCP connection: {error}");
                    accept_at = time::Instant::now() + Duration::from_secs(1);
                }
            },
            _ = housekeeping.tick() => {
                // Tells the host that this still runs
                to_host.send(Message::Ping(Default::default())).await?;
                let now = Instant::now();
                sockets.tcp.retain(|_, tcp| tcp.expires_at > now);
                forwarder.time_passed(now);
            }
            () = time::sleep_until(timeout.into()) => {
                forwarder.time_passed(Instant::now());
            }
        }
    }
}

/// An IPv4 address as itself, which a socket for both IPv4 and IPv6 shows as
/// an IPv6 address.
fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// What one user can have many addresses of
fn network(addr: SocketAddr) -> IpAddr {
    match addr.ip() {
        IpAddr::V6(ip) => {
            let prefix = u128::from(ip) & (u128::MAX << 64);
            IpAddr::V6(prefix.into())
        }
        ip => ip,
    }
}

struct Sockets {
    is_ipv6: bool,
    udp: UdpSocket,
    tcp: HashMap<SocketAddr, TcpConnection>,
    events: mpsc::Sender<TcpEvent>,
}

/// A packet from a TCP connection, or none once it closed
type TcpEvent = (SocketAddr, Option<Vec<u8>>);

struct TcpConnection {
    packets: mpsc::Sender<Vec<u8>>,
    expires_at: Instant,
    /// Reads and writes, until this is dropped
    _tasks: JoinSet<()>,
}

impl Sockets {
    /// Sends a packet, or drops it if the network is too slow for it.
    fn send(&self, packet: Transmit) {
        let destination = packet.destination;
        if packet.proto != Protocol::Udp {
            if let Some(tcp) = self.tcp.get(&destination) {
                let _ = tcp.packets.try_send(packet.contents.to_vec());
            }
            return;
        }
        let destination = match destination.ip() {
            IpAddr::V4(ip) if self.is_ipv6 => {
                (ip.to_ipv6_mapped(), destination.port()).into()
            }
            _ => destination,
        };
        let _ = self.udp.try_send_to(&packet.contents, destination);
    }

    fn open(&mut self, stream: TcpStream, source: SocketAddr) {
        let others = self.tcp.keys();
        let same_network =
            others.filter(|&&addr| network(addr) == network(source));
        if self.tcp.len() >= MAX_TCP_CONNECTIONS
            || same_network.count() >= MAX_TCP_CONNECTIONS_PER_NETWORK
        {
            return;
        }
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        let (packets, queued) = mpsc::channel(MAX_QUEUED_PACKETS);
        let events = self.events.clone();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let _ = read_packets(reader, source, &events).await;
            let _ = events.send((source, None)).await;
        });
        tasks.spawn(write_packets(writer, queued));
        self.tcp.insert(
            source,
            TcpConnection {
                packets,
                expires_at: Instant::now() + TCP_START_TIMEOUT,
                _tasks: tasks,
            },
        );
    }
}

/// Media over TCP has the length of each packet before it (RFC 4571).
async fn read_packets(
    mut reader: OwnedReadHalf,
    source: SocketAddr,
    events: &mpsc::Sender<TcpEvent>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    loop {
        let length = usize::from(reader.read_u16().await?);
        if length > MAX_PACKET_BYTES {
            return Err("the packet is too large".into());
        }
        let mut packet = vec![0; length];
        reader.read_exact(&mut packet).await?;
        events.send((source, Some(packet))).await?;
    }
}

async fn write_packets(
    mut writer: OwnedWriteHalf,
    mut packets: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(packet) = packets.recv().await {
        let Ok(length) = u16::try_from(packet.len()) else {
            continue;
        };
        let framed = [&length.to_be_bytes()[..], &packet].concat();
        if writer.write_all(&framed).await.is_err() {
            break;
        }
    }
}
