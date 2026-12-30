use std::error::Error;

use runelink_client::ws::{Connection, ConnectionOptions, TransportSecurity};
use runelink_types::{
    AuthTokenAccessRequest, AuthTokenPasswordRequest, ClientWsReply,
    ClientWsRequest, Host, Message, NewMessage, SignupRequest, TextChannelRef,
    UserRef,
};

pub const PASSWORD: &str = "correct horse battery staple";

/// Sends a request and takes the value out of the reply it expects.
macro_rules! request {
    ($client:expr, $request:expr, $reply:pat => $value:expr) => {
        match $client.connection.request($request).await? {
            $reply => $value,
            other => return Err(format!("unexpected reply: {other:?}").into()),
        }
    };
}
pub(crate) use request;

/// A user's connection to their home host.
pub struct Client {
    pub user_ref: UserRef,
    pub connection: Connection,
}

impl Client {
    fn new(host: &Host, name: &str) -> Result<Self, Box<dyn Error>> {
        let mut options = ConnectionOptions::host(host.clone());
        options.transport_security = TransportSecurity::InsecureOnly;
        let connection = Connection::new(options)?;
        Ok(Self {
            user_ref: UserRef::new(name.into(), host.clone()),
            connection,
        })
    }

    pub async fn sign_up(
        host: &Host,
        name: &str,
    ) -> Result<(), Box<dyn Error>> {
        let client = Self::new(host, name)?;
        let signup = SignupRequest {
            name: name.into(),
            password: PASSWORD.into(),
        };
        request!(
            client,
            ClientWsRequest::AuthSignup(signup),
            ClientWsReply::AuthSignup(_) => Ok(())
        )
    }

    /// Connects with the user's password, returning an access token too.
    pub async fn log_in(
        host: &Host,
        name: &str,
    ) -> Result<(Self, String), Box<dyn Error>> {
        let client = Self::new(host, name)?;
        let login = AuthTokenPasswordRequest {
            username: name.into(),
            password: PASSWORD.into(),
            scope: None,
            client_id: None,
            session_name: None,
        };
        let token = request!(
            client,
            ClientWsRequest::AuthTokenPassword(login),
            ClientWsReply::AuthToken(tokens) => tokens.access_token
        );
        Ok((client, token))
    }

    /// Connects as a seeded user, with their API token.
    pub async fn connect_seeded(
        host: &Host,
        name: &str,
    ) -> Result<Self, Box<dyn Error>> {
        Self::connect(host, name, &format!("rune_{name}")).await
    }

    /// Connects as a client that logged in before does.
    pub async fn connect(
        host: &Host,
        name: &str,
        access_token: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let client = Self::new(host, name)?;
        let access = AuthTokenAccessRequest {
            access_token: access_token.into(),
        };
        request!(
            client,
            ClientWsRequest::AuthTokenAccess(access),
            ClientWsReply::AuthTokenAccess(_) => Ok(client)
        )
    }

    /// Sends a message as the web client does.
    pub async fn send(
        &self,
        text_channel_ref: &TextChannelRef,
    ) -> Result<Message, Box<dyn Error>> {
        let new_message = NewMessage {
            author: self.user_ref.clone(),
            body: "Some words in a message.".into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: None,
            profile_id: None,
            displayed_created_at: None,
        };
        let request = ClientWsRequest::MessagesCreate {
            text_channel_ref: text_channel_ref.clone(),
            new_message,
            mark_read: true,
        };
        request!(
            self,
            request,
            ClientWsReply::MessagesCreate(message) => Ok(message)
        )
    }
}
