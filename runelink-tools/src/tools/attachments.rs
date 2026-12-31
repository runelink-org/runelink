use imagesize::ImageType;
use runelink_client::requests;
use runelink_types::{
    Host, ServerChannelRef, TextChannelRef,
    asset::{Asset, AssetId, AssetRef, AssetUrl, NewAsset},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Content, Effect, Error, Result, Session, Tool,
    text::{Text, id_on},
};

/// The largest image to give to models, which often refuse larger ones.
const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;

/// The most pixels per side of images that models accept.
const MAX_IMAGE_PIXELS: usize = 8000;

/// The longest text to give to models, which takes up their context.
const MAX_TEXT_BYTES: usize = 50 * 1024;

#[derive(Serialize)]
pub struct AttachmentView {
    asset_ref: Text<AssetRef>,
    name: String,
    content_type: String,
    size: u64,
    /// Only with messages that were read.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

impl AttachmentView {
    pub fn new(host: &Host, asset: Asset, urls: &[AssetUrl]) -> Self {
        Self {
            url: urls
                .iter()
                .find(|url| url.asset_id == asset.id)
                .map(|url| url.url.clone()),
            asset_ref: Text(AssetRef::new(host.clone(), asset.id)),
            name: asset.name,
            content_type: asset.content_type,
            size: asset.size,
        }
    }
}

/// The IDs of a message's attachments, which must be on its host.
pub fn asset_ids(
    host: &Host,
    assets: Vec<Text<AssetRef>>,
) -> Result<Vec<AssetId>> {
    assets
        .into_iter()
        .map(|Text(asset_ref)| id_on(host, "attachments", asset_ref))
        .collect()
}

/// Upload a file to attach to a message, with either its `text` or its `size`.
/// With `size`, send the file in an HTTP PUT request to the `upload_url` this
/// returns within a few minutes, such as with `curl -T`, and then call
/// `finish_upload`. Files that aren't attached within an hour are deleted.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadAttachment {
    /// Where the message will be, or the channel that it will start a thread
    /// in.
    text_channel_ref: Option<Text<TextChannelRef>>,
    /// For a new post, the `channel_ref` of its forum instead.
    forum_ref: Option<Text<ServerChannelRef>>,
    /// The file's name, such as `notes.md`.
    name: String,
    /// Such as `text/markdown`.
    content_type: String,
    /// All of the file, if it is text.
    text: Option<String>,
    /// The file's exact size in bytes.
    size: Option<u64>,
}

#[derive(Serialize)]
pub struct Upload {
    asset_ref: Text<AssetRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload_url: Option<String>,
}

impl Tool for UploadAttachment {
    const NAME: &'static str = "upload_attachment";
    const EFFECT: Effect = Effect::Create;
    type Output = Upload;

    async fn run(self, session: &Session) -> Result<Upload> {
        let size = match (&self.text, self.size) {
            (Some(text), None) => text.len() as u64,
            (None, Some(size)) => size,
            _ => {
                return Err(Error::InvalidArguments(
                    "either text or size must be set".into(),
                ));
            }
        };
        let text_channel_ref = match (self.text_channel_ref, self.forum_ref) {
            (Some(Text(text_channel_ref)), None) => text_channel_ref,
            (None, Some(Text(forum_ref))) => requests::channels::fetch_by_id(
                &session.client,
                &session.api_url,
                &session.access_token,
                &forum_ref,
            )
            .await?
            .text_channel_ref()
            .ok_or_else(|| {
                Error::InvalidArguments("forum_ref: expected a forum".into())
            })?,
            _ => {
                return Err(Error::InvalidArguments(
                    "either text_channel_ref or forum_ref must be set".into(),
                ));
            }
        };
        let upload = requests::assets::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &text_channel_ref,
            &NewAsset {
                name: self.name,
                content_type: self.content_type,
                size,
            },
        )
        .await?;
        let asset_ref = AssetRef::new(text_channel_ref.host, upload.asset.id);
        let Some(text) = self.text else {
            return Ok(Upload {
                asset_ref: Text(asset_ref),
                upload_url: Some(upload.url),
            });
        };
        let (client, url) = session.file_location(&asset_ref.host, &upload.url);
        requests::assets::send_file(client, &url, size, text)
            .await
            .map_err(Error::file)?;
        finish(session, &asset_ref).await?;
        Ok(Upload {
            asset_ref: Text(asset_ref),
            upload_url: None,
        })
    }
}

/// Finish an upload once its file was sent to its `upload_url`, so that a
/// message can have it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishUpload {
    /// From `upload_attachment`.
    asset_ref: Text<AssetRef>,
}

impl Tool for FinishUpload {
    const NAME: &'static str = "finish_upload";
    const EFFECT: Effect = Effect::Update;
    type Output = AttachmentView;

    async fn run(self, session: &Session) -> Result<AttachmentView> {
        let asset = finish(session, &self.asset_ref.0).await?;
        Ok(AttachmentView::new(&self.asset_ref.0.host, asset, &[]))
    }
}

async fn finish(session: &Session, asset_ref: &AssetRef) -> Result<Asset> {
    Ok(requests::assets::complete(
        &session.client,
        &session.api_url,
        &session.access_token,
        asset_ref,
    )
    .await?)
}

/// Read an attachment of a message. The result has text of up to 50 KiB, and
/// PNG, JPEG, GIF, and WebP images of up to 3 MiB. Other files can only be
/// downloaded from `url`, which works for a few minutes, for anyone who has it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadAttachment {
    asset_ref: Text<AssetRef>,
}

#[derive(Serialize)]
pub struct Attachment {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip)]
    image: Option<Content>,
    /// Why the file couldn't be read here. Its URL may still work.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Tool for ReadAttachment {
    const NAME: &'static str = "read_attachment";
    const EFFECT: Effect = Effect::Read;
    type Output = Attachment;

    async fn run(self, session: &Session) -> Result<Attachment> {
        let AssetRef { host, id } = self.asset_ref.0;
        let asset_url = requests::assets::fetch_urls(
            &session.client,
            &session.api_url,
            &session.access_token,
            &host,
            &[id],
            false,
        )
        .await?
        .into_iter()
        .find(|url| url.asset_id == id)
        .ok_or(Error::NoAttachment)?;
        let mut attachment = Attachment {
            url: asset_url.url,
            text: None,
            image: None,
            error: None,
        };
        let file = match download_small(session, &host, &attachment.url).await {
            Ok(Some(file)) => file,
            Ok(None) => return Ok(attachment),
            Err(error) => {
                attachment.error = Some(Error::file(error).to_string());
                return Ok(attachment);
            }
        };
        if let Some(content_type) = image_type(&file) {
            attachment.image = Some(Content::Image {
                content_type,
                data: file,
            });
        } else if file.len() <= MAX_TEXT_BYTES {
            attachment.text =
                String::from_utf8(file).ok().filter(|t| is_plain_text(t));
        }
        Ok(attachment)
    }

    fn content(output: Attachment) -> Result<Vec<Content>> {
        let mut content = vec![Content::json(&output)?];
        content.extend(output.image);
        Ok(content)
    }
}

/// Download a file, or none if it is too large to give to models.
async fn download_small(
    session: &Session,
    host: &Host,
    url: &str,
) -> runelink_client::Result<Option<Vec<u8>>> {
    let (client, url) = session.file_location(host, url);
    let mut response = requests::assets::download(client, &url).await?;
    let mut file = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if file.len() + chunk.len() > MAX_IMAGE_BYTES {
            return Ok(None);
        }
        file.extend_from_slice(&chunk);
    }
    Ok(Some(file))
}

/// The content type of an image that models can see. What its uploader said it
/// is may be wrong. Models refuse larger images, and those whose header is
/// damaged, and with them everything else they are sent.
fn image_type(file: &[u8]) -> Option<&'static str> {
    let content_type = match imagesize::image_type(file).ok()? {
        ImageType::Png => "image/png",
        ImageType::Jpeg => "image/jpeg",
        ImageType::Gif => "image/gif",
        ImageType::Webp => "image/webp",
        _ => return None,
    };
    let size = imagesize::blob_size(file).ok()?;
    let is_shown = |pixels| (1..=MAX_IMAGE_PIXELS).contains(&pixels);
    (is_shown(size.width) && is_shown(size.height)).then_some(content_type)
}

fn is_plain_text(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_only_get_images_they_accept() {
        let png = |width: u32| {
            [
                b"\x89PNG\r\n\x1A\n\0\0\0\rIHDR",
                &width.to_be_bytes()[..],
                &[0, 0, 0, 1],
            ]
            .concat()
        };
        assert_eq!(image_type(&png(8000)), Some("image/png"));
        assert_eq!(image_type(&png(8001)), None);
        assert_eq!(image_type(&png(0)), None);
        assert_eq!(image_type(&png(1)[..12]), None);
        assert_eq!(image_type(b"BM bitmap"), None);
    }
}
