use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, Header};
use reqwest::header::AUTHORIZATION;
use runelink_client::requests;
use runelink_types::{
    CapabilityHello, EventId, FederationClaims, FederationWsEnvelope,
    FederationWsReply, FederationWsRequest, FederationWsUpdate, RequestId,
    UserAccount, WsError, capability::versions::NEGOTIATION_VERSION,
};
use tokio::{net::TcpStream, time};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

use crate::{TIMEOUT, host::TestHost};

/// A connection to a host in another one's name, for what no real host sends.
pub struct TestPeer(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl TestPeer {
    pub async fn connect(host: &TestHost, peer: &TestHost) -> Self {
        let api_url = host.host.api_url(false);
        let claims = FederationClaims::new(
            peer.host.api_url(false),
            api_url.clone(),
            ::time::Duration::minutes(5),
        );
        let header = Header::new(Algorithm::EdDSA);
        let token = jsonwebtoken::encode(&header, &claims, &peer.signing_key())
            .unwrap();
        let url = host.host.federation_ws_url(false);
        let mut request = url.into_client_request().unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let (socket, _) = connect_async(request).await.unwrap();
        let mut connection = Self(socket);

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let supported = requests::capabilities(&client, &api_url).await;
        let hello = CapabilityHello {
            negotiation_version: NEGOTIATION_VERSION,
            capabilities: supported.unwrap().federation_websocket,
        };
        connection.send(FederationWsEnvelope::Hello(hello)).await;
        connection
    }

    async fn send(&mut self, envelope: FederationWsEnvelope) {
        let text = serde_json::to_string(&envelope).unwrap();
        self.0.send(Message::Text(text.into())).await.unwrap();
    }

    pub async fn update(&mut self, update: FederationWsUpdate) {
        let event_id = EventId::new();
        self.send(FederationWsEnvelope::Update { event_id, update })
            .await;
    }

    /// Sends a request for a user, and waits for its reply.
    pub async fn request(
        &mut self,
        user: UserAccount,
        request: FederationWsRequest,
    ) -> Result<FederationWsReply, WsError> {
        let sent_id = RequestId::new();
        self.send(FederationWsEnvelope::Request {
            request_id: sent_id,
            event_id: EventId::new(),
            delegated_user: Some(user),
            request,
        })
        .await;
        time::timeout(TIMEOUT, async {
            loop {
                let Message::Text(text) = self.0.next().await.unwrap().unwrap()
                else {
                    continue;
                };
                match serde_json::from_str(&text).unwrap() {
                    FederationWsEnvelope::Reply {
                        request_id, reply, ..
                    } if request_id == sent_id => return Ok(reply),
                    FederationWsEnvelope::Error {
                        request_id, error, ..
                    } if request_id == Some(sent_id) => return Err(error),
                    _ => {}
                }
            }
        })
        .await
        .expect("the host didn't reply in time")
    }
}
