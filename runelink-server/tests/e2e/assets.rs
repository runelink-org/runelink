//! Uploading files, attaching them to messages, and downloading them.

use std::{
    collections::HashMap,
    fs, io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, Uri},
};
use futures_util::stream;
use reqwest::{Response, StatusCode, header};
use runelink_client::ws::{Error, HostErrorKind};
use runelink_types::{
    AssetId, AssetRef, ClientWsReply, ClientWsRequest, UserAssetLimitsUpdate,
    asset::{Asset, AssetUrls},
};
use tokio::{
    net::TcpListener,
    sync::mpsc::{self, Sender},
    task::JoinHandle,
    time,
};

use crate::{
    TIMEOUT,
    host::{MAX_ASSET_BYTES, MAX_DAILY_UPLOAD_BYTES, TestHost},
    user::{PASSWORD, TestUser, http_client, put},
};

async fn get(url: &str, range: Option<&str>) -> Response {
    let mut request = http_client().get(url);
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    request.send().await.unwrap()
}

async fn wait_until(is_done: impl Fn() -> bool) {
    time::timeout(TIMEOUT, async {
        while !is_done() {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("it didn't happen in time");
}

/// Starts sending a file, of which the sender sends the rest.
async fn put_slowly(
    url: &str,
    start: &'static str,
) -> (Sender<io::Result<&'static str>>, JoinHandle<Response>) {
    let (sender, chunks) = mpsc::channel(1);
    let chunks = stream::unfold(chunks, |mut chunks| async {
        chunks.recv().await.map(|chunk| (chunk, chunks))
    });
    let body = reqwest::Body::wrap_stream(chunks);
    let request = http_client().put(url).body(body).send();
    let response = tokio::spawn(async { request.await.unwrap() });
    sender.send(Ok(start)).await.unwrap();
    (sender, response)
}

fn assert_refused<T>(result: Result<T, Error>, kind: HostErrorKind) {
    match result {
        Err(Error::Host(error)) if error.kind == kind => {}
        Err(error) => panic!("expected {kind:?}, not {error:?}"),
        Ok(_) => panic!("expected {kind:?}"),
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_on_other_hosts_exchange_attachments() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let outsider = TestUser::sign_up(&host, "outsider").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;

    let first = bob.upload(&text_channel, "first file").await;
    let second = bob.upload(&text_channel, "second file").await;
    let message = bob
        .send_attachments(&text_channel, vec![second.id, first.id])
        .await
        .unwrap();
    assert_eq!(message.attachments, [second.clone(), first.clone()]);
    assert_eq!(alice.next_message().await, message);
    assert_eq!(bob.messages(&text_channel).await, [message]);

    for user in [&alice, &bob] {
        let ids = vec![second.id];
        let urls = user.asset_urls(&host.host, ids.clone(), false).await;
        let [url] = &urls.unwrap()[..] else {
            panic!("expected one URL")
        };
        let response = get(&url.url, None).await;
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "inline; filename*=UTF-8''R%C3%A9sum%C3%A9%2Etxt"
        );
        assert_eq!(response.text().await.unwrap(), "second file");
        let part = get(&url.url, Some("bytes=7-")).await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.text().await.unwrap(), "file");

        let urls = user.asset_urls(&host.host, ids, true).await.unwrap();
        let response = get(&urls[0].url, None).await;
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename*=UTF-8''R%C3%A9sum%C3%A9%2Etxt"
        );
    }
    let urls = outsider
        .asset_urls(&host.host, vec![second.id], false)
        .await;
    assert_eq!(urls.unwrap(), []);
}

/// Checks that URLs were sent at once, and that they work.
async fn assert_sent(urls: &AssetUrls, asset: &Asset, file: &str) {
    assert_eq!(urls.deferred_asset_urls, []);
    let [url] = &urls.asset_urls[..] else {
        panic!("expected one URL")
    };
    assert_eq!(url.asset_id, asset.id);
    let lifetime = url.expires_at - ::time::OffsetDateTime::now_utc();
    assert_eq!(lifetime.whole_hours(), 23);
    assert_eq!(get(&url.url, None).await.text().await.unwrap(), file);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn messages_come_with_the_urls_of_their_attachments() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    let asset = bob.upload(&text_channel, "file").await;
    bob.send_attachments(&text_channel, vec![asset.id])
        .await
        .unwrap();

    for user in [&mut alice, &mut bob] {
        let urls = user.next_asset_urls().await;
        assert_sent(&urls, &asset, "file").await;
        let (_, urls) = user.messages_with_urls(&text_channel, false).await;
        assert_sent(&urls, &asset, "file").await;
    }

    // Only another host's take longer
    let (_, urls) = alice.messages_with_urls(&text_channel, true).await;
    assert_sent(&urls, &asset, "file").await;
    let (_, urls) = bob.messages_with_urls(&text_channel, true).await;
    assert_eq!(urls.asset_urls, []);
    assert_eq!(urls.deferred_asset_urls, [asset.id]);
    let urls = bob.next_asset_urls().await;
    assert_sent(&urls, &asset, "file").await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn only_uploaders_attach_new_files() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&host, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    let asset = alice.upload(&text_channel, "file").await;

    // Otherwise it would be deleted along with Bob's message
    let taken = bob.send_attachments(&text_channel, vec![asset.id]).await;
    assert_refused(taken, HostErrorKind::BadRequest);
    alice
        .send_attachments(&text_channel, vec![asset.id])
        .await
        .unwrap();
    bob.send_attachments(&text_channel, vec![asset.id])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn completed_files_stay_the_same() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let upload = alice.start_upload(&text_channel, 5).await.unwrap();
    put(&upload.url, "first").await.unwrap();

    let (sender, response) = put_slowly(&upload.url, "oth").await;
    let part = host.asset_dir().join(format!("{}.part", upload.asset.id));
    wait_until(|| part.exists()).await;
    let asset_ref = AssetRef::new(host.host.clone(), upload.asset.id);
    let complete = || {
        let asset_ref = asset_ref.clone();
        alice.request(ClientWsRequest::AssetsComplete { asset_ref })
    };
    assert_refused(complete().await, HostErrorKind::Conflict);
    sender.send(Ok("er")).await.unwrap();
    drop(sender);
    let response = time::timeout(TIMEOUT, response).await.unwrap().unwrap();
    assert!(response.status().is_success());
    complete().await.unwrap();
    assert!(put(&upload.url, "third").await.is_err());

    let urls = alice
        .asset_urls(&host.host, vec![upload.asset.id], false)
        .await;
    let file = get(&urls.unwrap()[0].url, None).await;
    assert_eq!(file.text().await.unwrap(), "other");
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn photos_lose_their_metadata() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();

    // Its second part ends after the file
    let damaged = "\0\0\0\x08ftyp\0\0\0\x7Fmoov";
    let size = damaged.len() as u64;
    let upload = alice.start_upload(&text_channel, size).await.unwrap();
    assert!(put(&upload.url, damaged).await.is_err());

    let photo = |comment: &[u8; 6]| {
        [b"\xFF\xD8\xFF\xFE\0\x08", &comment[..], b"\xFF\xD9"].concat()
    };
    let size = photo(b"SECRET").len() as u64;
    let upload = alice.start_upload(&text_channel, size).await.unwrap();
    let response = http_client()
        .put(&upload.url)
        .body(photo(b"SECRET"))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let file = fs::read(host.asset_dir().join(upload.asset.id.to_string()));
    assert_eq!(file.unwrap(), photo(&[0; 6]));
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn deleting_an_asset_stops_its_upload() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let upload = alice.start_upload(&text_channel, 10).await.unwrap();

    let (_sender, response) = put_slowly(&upload.url, "first").await;
    let part = host.asset_dir().join(format!("{}.part", upload.asset.id));
    wait_until(|| part.exists()).await;

    request!(
        alice,
        ClientWsRequest::AssetsDelete {
            asset_ref: AssetRef::new(host.host.clone(), upload.asset.id),
        },
        ClientWsReply::AssetsDelete => ()
    );
    // Although the client could still send the rest
    let response = time::timeout(TIMEOUT, response).await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    wait_until(|| !part.exists()).await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn empty_files_count_towards_the_limit() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    for _ in 0..MAX_DAILY_UPLOAD_BYTES / 4096 {
        alice.start_upload(&text_channel, 0).await.unwrap();
    }
    let too_much = alice.start_upload(&text_channel, 0).await;
    assert_refused(too_much, HostErrorKind::Conflict);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn deleting_a_message_deletes_its_files() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let asset = alice.upload(&text_channel, "file").await;
    let message = alice
        .send_attachments(&text_channel, vec![asset.id])
        .await
        .unwrap();
    let urls = alice
        .asset_urls(&host.host, vec![asset.id], false)
        .await
        .unwrap();
    let file = host.asset_dir().join(asset.id.to_string());
    assert!(file.exists());

    let deleted = request!(
        alice,
        ClientWsRequest::MessagesDelete {
            message_ref: message.to_ref(),
        },
        ClientWsReply::MessagesDelete(message) => message
    );
    assert_eq!(deleted.attachments, []);
    let response = get(&urls[0].url, None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let urls = alice.asset_urls(&host.host, vec![asset.id], false).await;
    assert_eq!(urls.unwrap(), []);

    // Restarting cleans up at once rather than within a minute
    let mut host = host;
    host.kill();
    host.run().await;
    wait_until(|| !file.exists()).await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn uploads_have_to_fit_and_finish_before_use() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let other_channel = alice.create_channel().await;
    let other_text_channel = other_channel.text_channel_ref().unwrap();

    let too_large = alice.start_upload(&text_channel, MAX_ASSET_BYTES + 1);
    assert_refused(too_large.await, HostErrorKind::BadRequest);

    let upload = alice
        .start_upload(&text_channel, MAX_ASSET_BYTES)
        .await
        .unwrap();
    // The first upload counts already
    let rest = MAX_DAILY_UPLOAD_BYTES - MAX_ASSET_BYTES;
    let too_much = alice.start_upload(&text_channel, rest + 1).await;
    assert_refused(too_much, HostErrorKind::Conflict);

    let file = "a".repeat(MAX_ASSET_BYTES as usize);
    for wrong_size in [&file[1..], &format!("{file}a")] {
        assert!(put(&upload.url, wrong_size).await.is_err());
    }
    assert_eq!(fs::read_dir(host.asset_dir()).unwrap().count(), 0);
    let asset_ids = vec![upload.asset.id];
    let unfinished = alice
        .send_attachments(&text_channel, asset_ids.clone())
        .await;
    assert_refused(unfinished, HostErrorKind::BadRequest);

    put(&upload.url, &file).await.unwrap();
    let asset_ref = AssetRef::new(host.host.clone(), upload.asset.id);
    // Again, like a client that missed the reply
    for _ in 0..2 {
        request!(
            alice,
            ClientWsRequest::AssetsComplete {
                asset_ref: asset_ref.clone(),
            },
            ClientWsReply::AssetsComplete(_) => ()
        );
    }
    // What others may have downloaded no longer changes
    assert!(put(&upload.url, &file).await.is_err());
    let elsewhere = alice
        .send_attachments(&other_text_channel, asset_ids.clone())
        .await;
    assert_refused(elsewhere, HostErrorKind::BadRequest);
    assert_eq!(alice.messages(&other_text_channel).await, []);
    alice
        .send_attachments(&text_channel, asset_ids)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn edits_add_remove_and_reorder_attachments() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;

    let first = bob.upload(&text_channel, "first").await;
    let second = bob.upload(&text_channel, "second").await;
    let message = bob
        .send_attachments(&text_channel, vec![first.id, second.id])
        .await
        .unwrap();
    alice.next_message().await;
    let third = bob.upload(&text_channel, "third").await;
    let edited = bob
        .edit_attachments(&message, vec![third.id, second.id])
        .await
        .unwrap();
    assert_eq!(edited.attachments, [third.clone(), second.clone()]);
    assert!(edited.edited_at.is_some());
    assert_eq!(alice.next_message().await, edited);
    let urls = bob.asset_urls(&host.host, vec![first.id], false).await;
    assert_eq!(urls.unwrap(), []);

    // Nothing is deleted when an edit fails
    let others = alice.upload(&text_channel, "Alice's").await;
    for ids in [vec![others.id], vec![first.id], vec![third.id, third.id]] {
        let refused = bob.edit_attachments(&edited, ids).await;
        assert_refused(refused, HostErrorKind::BadRequest);
    }
    let messages = bob.messages(&text_channel).await;
    assert_eq!(messages, std::slice::from_ref(&edited));

    // Hosts accept empty messages
    let empty = bob.edit_attachments(&edited, Vec::new()).await.unwrap();
    assert_eq!(empty.attachments, []);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn uploads_never_attached_are_deleted() {
    let mut host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let attached = alice.upload(&text_channel, "attached").await;
    let old = alice.upload(&text_channel, "old").await;
    alice
        .send_attachments(&text_channel, vec![attached.id])
        .await
        .unwrap();
    host.execute(
        "UPDATE assets SET created_at = created_at - INTERVAL '2 hours',
         completed_at = completed_at - INTERVAL '2 hours'",
    )
    .await;
    let new = alice.upload(&text_channel, "new").await;

    // Restarting cleans up at once rather than within a minute
    host.kill();
    host.run().await;
    let file = |id| host.asset_dir().join(format!("{id}"));
    wait_until(|| !file(old.id).exists()).await;
    assert!(file(attached.id).exists());
    assert!(file(new.id).exists());
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn host_admins_set_the_limits_of_users() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let admin = TestUser::sign_up(&host, "admin").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let channel = admin.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    let set_daily = |bytes| UserAssetLimitsUpdate {
        file_size: None,
        daily_upload: Some(bytes),
    };

    let refused = admin.update_user_limits(&bob.user_ref, set_daily(Some(1)));
    assert_refused(refused.await, HostErrorKind::Forbidden);
    host.execute("UPDATE users SET role = 'admin' WHERE name = 'admin'")
        .await;

    // What was uploaded today counts even if it is deleted
    let upload = bob.start_upload(&text_channel, MAX_ASSET_BYTES).await;
    request!(
        bob,
        ClientWsRequest::AssetsDelete {
            asset_ref: AssetRef::new(
                host.host.clone(),
                upload.unwrap().asset.id,
            ),
        },
        ClientWsReply::AssetsDelete => ()
    );
    let over_default = bob.start_upload(&text_channel, MAX_ASSET_BYTES).await;
    assert_refused(over_default, HostErrorKind::Conflict);
    let higher = MAX_DAILY_UPLOAD_BYTES * 2;
    let limits = admin
        .update_user_limits(&bob.user_ref, set_daily(Some(higher)))
        .await
        .unwrap();
    assert_eq!(limits.daily_upload.bytes, higher);
    assert!(!limits.daily_upload.is_default);
    assert!(limits.file_size.is_default);
    // Refused uploads don't count
    assert_eq!(limits.uploaded_today_bytes, MAX_ASSET_BYTES);
    bob.start_upload(&text_channel, MAX_ASSET_BYTES)
        .await
        .unwrap();

    let limits = admin
        .update_user_limits(
            &bob.user_ref,
            UserAssetLimitsUpdate {
                file_size: Some(Some(10)),
                daily_upload: Some(None),
            },
        )
        .await
        .unwrap();
    assert!(limits.daily_upload.is_default);
    host.execute("UPDATE user_asset_limits SET uploaded_on = uploaded_on - 1")
        .await;
    bob.start_upload(&text_channel, 10).await.unwrap();
    let too_large = bob.start_upload(&text_channel, 11).await;
    assert_refused(too_large, HostErrorKind::BadRequest);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn asset_stores_can_have_a_total_limit() {
    let host = TestHost::start().await;
    let admin = TestUser::sign_up(&host, "admin").await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = admin.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let other_channel = admin.create_channel().await;
    alice.join(channel.server_ref()).await;
    let refused = alice.update_store_limit(&text_channel, None).await;
    assert_refused(refused, HostErrorKind::Forbidden);
    host.execute("UPDATE users SET role = 'admin' WHERE name = 'admin'")
        .await;

    let lower = MAX_ASSET_BYTES + 10_000;
    let limits = admin.update_store_limit(&text_channel, Some(lower)).await;
    let limits = limits.unwrap();
    assert_eq!((limits.total_size, limits.used_bytes), (Some(lower), 0));
    // Together, although each of them could upload it alone
    let (first, second) = tokio::join!(
        admin.start_upload(&text_channel, MAX_ASSET_BYTES),
        alice.start_upload(&text_channel, MAX_ASSET_BYTES),
    );
    assert!(first.is_ok() != second.is_ok(), "one of them should fit");
    let elsewhere = other_channel.text_channel_ref().unwrap();
    admin.start_upload(&elsewhere, 20_000).await.unwrap();

    let limits = admin.update_store_limit(&text_channel, None).await.unwrap();
    assert_eq!(limits.total_size, None);
    assert_eq!(limits.used_bytes, MAX_ASSET_BYTES);
    admin.start_upload(&text_channel, 20_000).await.unwrap();
}

/// The files of a storage service by path, or `None` while it is down.
type StoredFiles = Arc<Mutex<Option<HashMap<String, (HeaderMap, Bytes)>>>>;

/// Responds as an S3-compatible service, but without checking signatures. It
/// takes a while to store a file that contains "slow".
async fn respond(
    State(files): State<StoredFiles>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Bytes) {
    if body == "slow" {
        time::sleep(Duration::from_secs(1)).await;
    }
    let mut files = files.lock().unwrap();
    let Some(files) = files.as_mut() else {
        return (StatusCode::SERVICE_UNAVAILABLE, Bytes::new());
    };
    let path = uri.path().to_owned();
    match method {
        Method::PUT => {
            files.insert(path, (headers, body));
            (StatusCode::OK, Bytes::new())
        }
        Method::DELETE => {
            files.remove(&path);
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        _ => files.get(&path).map_or_else(
            || (StatusCode::NOT_FOUND, Bytes::new()),
            |(_, body)| (StatusCode::OK, body.clone()),
        ),
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn files_can_be_stored_in_a_bucket() {
    let mut host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    let earlier = alice.upload(&text_channel, "earlier").await;
    let attachments = vec![earlier.id];
    let sent = alice.send_attachments(&text_channel, attachments).await;
    let unfinished = alice.start_upload(&text_channel, 10).await.unwrap();
    put(&unfinished.url, "unfinished").await.unwrap();
    let damaged = alice.upload(&text_channel, "damaged").await;
    let damaged_file = host.asset_dir().join(damaged.id.to_string());
    fs::write(&damaged_file, "damaged, and too long").unwrap();
    // As if it was deleted just before the host stopped
    let deleted = AssetId::new();
    let deleted_file = host.asset_dir().join(deleted.to_string());
    fs::write(&deleted_file, "deleted").unwrap();
    host.execute(&format!(
        "INSERT INTO deleted_asset_files (asset_id) VALUES ('{deleted}')"
    ))
    .await;

    let files: StoredFiles = Arc::new(Mutex::new(Some(HashMap::new())));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let service = Router::new().fallback(respond).with_state(files.clone());
    tokio::spawn(axum::serve(listener, service).into_future());
    host.kill();
    host.add_config(&format!(
        "[hosts.asset_storage]\n\
         type = \"s3\"\n\
         endpoint = {endpoint:?}\n\
         bucket = \"files\"\n\
         region = \"auto\"\n\
         access_key_id = \"key\"\n\
         secret_access_key = \"secret\"\n"
    ));
    host.run().await;
    let mut alice = TestUser::connect(&host, "alice");
    alice.log_in(PASSWORD).await.unwrap();

    let later = alice.upload(&text_channel, "later").await;
    wait_until(|| !deleted_file.exists()).await;
    assert!(damaged_file.exists());
    assert_eq!(fs::read_dir(host.asset_dir()).unwrap().count(), 1);
    let asset_ref = AssetRef::new(host.host.clone(), unfinished.asset.id);
    request!(
        alice,
        ClientWsRequest::AssetsComplete { asset_ref },
        ClientWsReply::AssetsComplete(_) => ()
    );
    let attachments = vec![later.id];
    alice
        .send_attachments(&text_channel, attachments)
        .await
        .unwrap();
    // Signing may take longer, so the message doesn't wait for it
    let promise = alice.next_asset_urls().await;
    assert_eq!(promise.deferred_asset_urls, [later.id]);
    assert_sent(&alice.next_asset_urls().await, &later, "later").await;
    let (_, urls) = alice.messages_with_urls(&text_channel, false).await;
    assert_eq!(urls.asset_urls.len(), 2);

    let ids = vec![earlier.id, later.id];
    let urls = alice.asset_urls(&host.host, ids, false).await.unwrap();
    assert_eq!(urls.len(), 2);
    for url in urls {
        assert!(url.url.starts_with(&format!("{endpoint}/files/")));
        assert!(url.url.contains("response-content-disposition=inline"));
        assert!(url.url.contains("X-Amz-Expires=86400"));
        let file = get(&url.url, None).await.text().await.unwrap();
        let is_earlier = url.asset_id == earlier.id;
        assert_eq!(file, if is_earlier { "earlier" } else { "later" });
    }
    let ids = vec![earlier.id];
    let urls = alice.asset_urls(&host.host, ids, true).await.unwrap();
    let query = "response-content-disposition=attachment";
    assert!(urls[0].url.contains(query));
    let path = format!("/files/{}", earlier.id);
    let headers = files.lock().unwrap().as_ref().unwrap()[&path].0.clone();
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename*=UTF-8''R%C3%A9sum%C3%A9%2Etxt"
    );

    let stored = files.lock().unwrap().take();
    let upload = alice.start_upload(&text_channel, 4).await.unwrap();
    assert!(matches!(
        put(&upload.url, "file").await,
        Err(runelink_client::Error::Host { error, .. })
            if error.kind == HostErrorKind::Unavailable
    ));
    *files.lock().unwrap() = stored;
    // The service still stores a file after its client disconnects, so it must
    // not replace a later one
    let slow = http_client().put(&upload.url).body("slow");
    let slow = slow.timeout(Duration::from_millis(500)).send().await;
    assert!(slow.unwrap_err().is_timeout());
    assert!(put(&upload.url, "file").await.is_err());
    let path_of_upload = format!("/files/{}", upload.asset.id);
    let content = || {
        let files = files.lock().unwrap();
        let file = files.as_ref().unwrap().get(&path_of_upload);
        file.map(|(_, content)| content.clone())
    };
    wait_until(|| content().is_some()).await;
    time::timeout(TIMEOUT, async {
        while put(&upload.url, "file").await.is_err() {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(content().unwrap(), "file");

    // Cleanups run when a host starts
    let message_ref = sent.unwrap().to_ref();
    request!(
        alice,
        ClientWsRequest::MessagesDelete { message_ref },
        ClientWsReply::MessagesDelete(_) => ()
    );
    host.kill();
    // As if it couldn't be moved earlier, and was then uploaded again
    let older_file = host.asset_dir().join(upload.asset.id.to_string());
    fs::write(&older_file, "old!").unwrap();
    host.run().await;
    wait_until(|| !files.lock().unwrap().as_ref().unwrap().contains_key(&path))
        .await;
    assert!(!older_file.exists());
    assert_eq!(content().unwrap(), "file");
}
