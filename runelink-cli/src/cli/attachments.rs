use std::{
    io,
    path::{Path, PathBuf},
};

use runelink_client::requests;
use runelink_types::{
    asset::{
        Asset, AssetId, AssetRef, DEFAULT_CONTENT_TYPE, MAX_ATTACHMENTS,
        NewAsset, format_size, is_file_name,
    },
    channel::TextChannelRef,
    host::Host,
    message::Message,
    metadata::Metadata,
};
use tokio::{fs::File, io::AsyncWriteExt};

use crate::{
    error::CliError,
    util::{ShowIds, list_label},
};

use super::{context::CliContext, input::unwrap_or_prompt};

/// The body of a new message, which is only prompted for without attachments
/// or `--no-body`.
pub fn body_or_prompt(
    body: &Option<String>,
    no_body: bool,
    attach: &[PathBuf],
    metadata: Option<&Metadata>,
    label: &str,
) -> Result<String, CliError> {
    if body.is_none() && (no_body || !attach.is_empty()) {
        return Ok(String::new());
    }
    let body = unwrap_or_prompt(body.clone(), label, "--body or --no-body")?;
    check_not_empty(&body, attach.len(), metadata)?;
    Ok(body)
}

/// Hosts accept messages that show nothing, but they are rarely intended
/// unless they have metadata.
pub fn check_not_empty(
    body: &str,
    attachment_count: usize,
    metadata: Option<&Metadata>,
) -> Result<(), CliError> {
    if body.trim().is_empty() && attachment_count == 0 && metadata.is_none() {
        return Err(CliError::InvalidArgument(
            "The message would be empty. Pass --no-body if that is intended."
                .into(),
        ));
    }
    Ok(())
}

pub fn check_attachment_count(count: usize) -> Result<(), CliError> {
    if count > MAX_ATTACHMENTS {
        return Err(CliError::InvalidArgument(format!(
            "Messages can have at most {MAX_ATTACHMENTS} attachments."
        )));
    }
    Ok(())
}

/// Files uploaded to attach to a message.
pub struct Uploads {
    host: Host,
    pub asset_ids: Vec<AssetId>,
}

impl Uploads {
    /// Upload the files to the text channel they will be sent in. If one
    /// fails, they are all deleted again.
    pub async fn upload(
        ctx: &mut CliContext<'_>,
        text_channel: &TextChannelRef,
        paths: &[PathBuf],
    ) -> Result<Self, CliError> {
        check_attachment_count(paths.len())?;
        let mut uploads = Self {
            host: text_channel.host.clone(),
            asset_ids: Vec::new(),
        };
        for path in paths {
            if let Err(error) = uploads.add(ctx, text_channel, path).await {
                uploads.delete(ctx).await;
                return Err(error);
            }
        }
        Ok(uploads)
    }

    async fn add(
        &mut self,
        ctx: &mut CliContext<'_>,
        text_channel: &TextChannelRef,
        path: &Path,
    ) -> Result<(), CliError> {
        let file_error = |reason: &str| {
            CliError::InvalidArgument(format!(
                "Can't attach {}: {reason}",
                path.display()
            ))
        };
        let io_error = |error: io::Error| file_error(&error.to_string());
        // Before opening it, which could wait forever for a named pipe
        let metadata = tokio::fs::metadata(path).await.map_err(io_error)?;
        if !metadata.is_file() {
            return Err(file_error("it isn't a file"));
        }
        let file = File::open(path).await.map_err(io_error)?;
        let new_asset = NewAsset {
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| file_error("its name isn't valid text"))?
                .into(),
            content_type: mime_guess::from_path(path)
                .first_raw()
                .unwrap_or(DEFAULT_CONTENT_TYPE)
                .into(),
            size: metadata.len(),
        };
        new_asset
            .validate()
            .map_err(|(_, error)| file_error(&error))?;
        let api_url = ctx.home_api_url().await?;
        let access_token = ctx.get_access_token().await?;
        let upload = requests::assets::create(
            ctx.client,
            &api_url,
            &access_token,
            text_channel,
            &new_asset,
        )
        .await?;
        self.asset_ids.push(upload.asset.id);
        requests::assets::send_file(
            ctx.client,
            &upload.url,
            new_asset.size,
            file,
        )
        .await?;
        // Sending the file may have outlasted the access token
        let access_token = ctx.get_access_token().await?;
        let asset_ref = AssetRef::new(self.host.clone(), upload.asset.id);
        requests::assets::complete(
            ctx.client,
            &api_url,
            &access_token,
            &asset_ref,
        )
        .await?;
        Ok(())
    }

    /// The result of sending or editing the message, deleting the files that
    /// it doesn't have. That is all of them if it failed, or if this was a
    /// retry and the message was sent before.
    pub async fn keep_attached<T>(
        mut self,
        ctx: &mut CliContext<'_>,
        result: Result<T, runelink_client::Error>,
        message: impl FnOnce(&T) -> Option<&Message>,
    ) -> Result<T, CliError> {
        if let Some(message) = result.as_ref().ok().and_then(message) {
            self.asset_ids.retain(|id| {
                !message.attachments.iter().any(|asset| asset.id == *id)
            });
        }
        // Hosts refuse to delete attached files, so this is safe even if the
        // message was sent and only the reply was lost
        self.delete(ctx).await;
        Ok(result?)
    }

    async fn delete(self, ctx: &mut CliContext<'_>) {
        for asset_id in self.asset_ids {
            let asset_ref = AssetRef::new(self.host.clone(), asset_id);
            if let Err(error) = delete(ctx, &asset_ref).await {
                log::warn!("Failed to delete the upload {asset_ref}: {error}");
            }
        }
    }
}

async fn delete(
    ctx: &mut CliContext<'_>,
    asset_ref: &AssetRef,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::assets::delete(ctx.client, &api_url, &access_token, asset_ref)
        .await?;
    Ok(())
}

#[derive(serde::Serialize)]
pub struct Download {
    asset: Asset,
    pub path: PathBuf,
}

/// Download assets of a host to a directory, without replacing files.
pub async fn download(
    ctx: &mut CliContext<'_>,
    host: &Host,
    assets: Vec<Asset>,
    dir: &Path,
) -> Result<Vec<Download>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let mut downloads = Vec::new();
    for asset in assets {
        // One at a time, so that URLs never expire during earlier downloads
        let access_token = ctx.get_access_token().await?;
        let urls = requests::assets::fetch_urls(
            ctx.client,
            &api_url,
            &access_token,
            host,
            &[asset.id],
            true,
        )
        .await?;
        let url = urls
            .iter()
            .find(|url| url.asset_id == asset.id)
            .ok_or_else(|| {
                CliError::NotFound(format!("{} was deleted.", asset.name))
            })?;
        let mut response =
            requests::assets::download(ctx.client, &url.url).await?;
        let (path, mut file) = create_file(dir, &asset.name).await?;
        let result: Result<(), CliError> = async {
            let wrong_size = || {
                CliError::InvalidArgument(format!(
                    "The host didn't send exactly the {} bytes of {}",
                    asset.size, asset.name
                ))
            };
            let mut received = 0;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(reqwest::Error::without_url)?
            {
                received += chunk.len() as u64;
                if received > asset.size {
                    return Err(wrong_size());
                }
                file.write_all(&chunk).await?;
            }
            if received != asset.size {
                return Err(wrong_size());
            }
            file.flush().await?;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            // Never leaves part of a file that looks complete
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
        downloads.push(Download { asset, path });
    }
    Ok(downloads)
}

/// Create a file with the name, or a numbered one if it is taken.
async fn create_file(
    dir: &Path,
    name: &str,
) -> Result<(PathBuf, File), CliError> {
    // Hosts choose the names
    if !is_file_name(name) {
        return Err(CliError::InvalidArgument(format!(
            "The attachment's name isn't a file name: {name:?}"
        )));
    }
    // Nor may they save a hidden file, such as one that a shell runs
    let name = match name.strip_prefix('.') {
        Some(rest) => format!("_{rest}"),
        None => name.into(),
    };
    for number in 0.. {
        let path = dir.join(numbered_name(&name, number));
        match File::create_new(&path).await {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(CliError::InvalidArgument(format!(
                    "Can't save {}: {error}",
                    path.display()
                )));
            }
        }
    }
    unreachable!("some number is free")
}

/// `photo.png`, then `photo (1).png`, and so on.
fn numbered_name(name: &str, number: u32) -> String {
    match name.rsplit_once('.') {
        _ if number == 0 => name.into(),
        Some((stem, extension)) => format!("{stem} ({number}).{extension}"),
        None => format!("{name} ({number})"),
    }
}

/// An attachment's name and size, for messages.
pub fn attachment_label(asset: &Asset, show_ids: ShowIds) -> String {
    list_label(
        format!("Attachment: {} ({})", asset.name, format_size(asset.size)),
        show_ids.own(asset.id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taken_names_are_numbered_before_the_extension() {
        assert_eq!(numbered_name("photo.png", 0), "photo.png");
        assert_eq!(numbered_name("photo.png", 1), "photo (1).png");
        assert_eq!(numbered_name("Makefile", 1), "Makefile (1)");
    }

    #[tokio::test]
    async fn downloads_are_never_hidden() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let (path, _) = create_file(&dir, ".bash_profile").await.unwrap();
        assert_eq!(path, dir.join("_bash_profile"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
