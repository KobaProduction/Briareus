//! Administrative file presentation: the Server-owned workspace is authoritative.
use super::{AdminState, ApiError};
use crate::{files::FileError, snapshots::WORKSPACE};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Query, State},
    http::{HeaderValue, header},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/files", get(file_list).delete(file_delete))
        .route(
            "/admin/api/files/upload",
            post(file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/admin/api/files/mkdir", post(file_mkdir))
        .route("/admin/api/files/download", get(file_download))
}

fn file_limit() -> usize {
    500
}
#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "file_limit")]
    limit: usize,
}
async fn file_list(
    State(s): State<AdminState>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=1000).contains(&q.limit) {
        return Err(ApiError::bad("invalid listing limit"));
    }
    let files = s.files.clone();
    let current = q.path.trim().trim_matches('/').to_owned();
    let parent = std::path::Path::new(&current)
        .parent()
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = q.path.clone();
    let listing = tokio::task::spawn_blocking(move || files.list(&path, q.offset, q.limit))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let (stats, meta) = s.snapshots.view(WORKSPACE).await?;
    Ok(Json(
        json!({"listing":listing,"current_path":current,"parent_path":parent,"stats":stats,"stats_meta":meta}),
    ))
}
#[derive(Deserialize)]
struct DeleteFile {
    path: String,
    #[serde(default)]
    recursive: bool,
}
async fn file_delete(
    State(s): State<AdminState>,
    Query(q): Query<DeleteFile>,
) -> Result<Json<Value>, ApiError> {
    let f = s.files.clone();
    let result = tokio::task::spawn_blocking(move || f.delete(&q.path, q.recursive))
        .await
        .map_err(|_| ApiError::unavailable())??;
    s.publish("management.events", "files.deleted", result.clone())
        .await;
    Ok(Json(result))
}
#[derive(Deserialize)]
struct DownloadFile {
    path: String,
}
fn download_disposition(name: &str) -> Result<HeaderValue, ApiError> {
    let encoded = url::form_urlencoded::byte_serialize(name.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}"))
        .map_err(|_| ApiError::bad("invalid filename"))
}

fn download_media_type(mime_type: &str) -> Result<HeaderValue, ApiError> {
    let mime_type = if mime_type.is_empty() {
        "application/octet-stream"
    } else {
        mime_type
    };
    HeaderValue::from_str(mime_type).map_err(|_| ApiError::bad("invalid media type"))
}

fn download_response(
    entry: crate::files::Entry,
    file: std::fs::File,
) -> Result<Response, ApiError> {
    let mut response = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(
        tokio::fs::File::from_std(file),
    )));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        download_disposition(&entry.name)?,
    );
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, download_media_type(&entry.mime_type)?);
    let length = HeaderValue::from_str(&entry.size_bytes.to_string())
        .map_err(|_| ApiError::unavailable())?;
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length);
    Ok(response)
}

async fn file_download(
    State(state): State<AdminState>,
    Query(query): Query<DownloadFile>,
) -> Result<Response, ApiError> {
    let files = state.files.clone();
    let (entry, file) = tokio::task::spawn_blocking(move || files.download(&query.path))
        .await
        .map_err(|_| ApiError::unavailable())??;
    download_response(entry, file)
}

struct DirectoryRequest {
    path: String,
    name: String,
}

impl DirectoryRequest {
    async fn parse(mut form: Multipart) -> Result<Self, ApiError> {
        let mut request = Self {
            path: String::new(),
            name: String::new(),
        };
        while let Some(field) = form
            .next_field()
            .await
            .map_err(|_| ApiError::bad("invalid form"))?
        {
            request.accept(field).await?;
        }
        Ok(request)
    }

    async fn accept(&mut self, field: axum::extract::multipart::Field<'_>) -> Result<(), ApiError> {
        match field.name() {
            Some("path") => {
                self.path = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("invalid path"))?
            }
            Some("name") => {
                self.name = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("invalid name"))?
            }
            _ => return Err(ApiError::bad("unknown form field")),
        }
        Ok(())
    }

    fn destination(&self) -> Result<String, ApiError> {
        let name = self.name.trim().trim_matches('/');
        if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") {
            return Err(ApiError::bad("a single directory name is required"));
        }
        Ok(format!("{}/{}", self.path.trim().trim_matches('/'), name))
    }
}

async fn file_mkdir(
    State(state): State<AdminState>,
    form: Multipart,
) -> Result<Json<Value>, ApiError> {
    let destination = DirectoryRequest::parse(form).await?.destination()?;
    let files = state.files.clone();
    let entry = tokio::task::spawn_blocking(move || files.mkdir(&destination))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let result = json!(entry);
    state
        .publish(
            "management.events",
            "files.directory_created",
            result.clone(),
        )
        .await;
    Ok(Json(result))
}

async fn bounded_field(mut field: axum::extract::multipart::Field<'_>) -> Result<String, ApiError> {
    let mut data = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|_| ApiError::bad("invalid multipart field"))?
    {
        if chunk.len() > 8192usize.saturating_sub(data.len()) {
            return Err(ApiError::bad("multipart field too large"));
        }
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).map_err(|_| ApiError::bad("invalid multipart text"))
}
#[derive(Default)]
struct UploadFields {
    path: String,
    filename: String,
    overwrite: bool,
    staged: Option<crate::files::StagedFile>,
}

impl UploadFields {
    async fn from_multipart(
        mut form: Multipart,
        files: &crate::files::Files,
    ) -> Result<Self, ApiError> {
        let mut upload = Self::default();
        while let Some(field) = form
            .next_field()
            .await
            .map_err(|_| ApiError::bad("invalid upload"))?
        {
            upload.accept(field, files).await?;
        }
        Ok(upload)
    }

    async fn accept(
        &mut self,
        field: axum::extract::multipart::Field<'_>,
        files: &crate::files::Files,
    ) -> Result<(), ApiError> {
        match field.name() {
            Some("path") => self.path = bounded_field(field).await?,
            Some("overwrite") => {
                self.overwrite = Self::parse_overwrite(bounded_field(field).await?)?
            }
            Some("file") if self.staged.is_none() => self.accept_file(field, files).await?,
            _ => return Err(ApiError::bad("unexpected multipart field")),
        }
        Ok(())
    }

    fn parse_overwrite(value: String) -> Result<bool, ApiError> {
        match value.as_str() {
            "true" | "1" | "on" => Ok(true),
            "false" | "0" | "off" => Ok(false),
            _ => Err(ApiError::bad("invalid overwrite")),
        }
    }

    fn filename(name: Option<&str>) -> Result<String, ApiError> {
        let filename = std::path::Path::new(name.unwrap_or("upload.bin"))
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| ApiError::bad("invalid filename"))?;
        if filename.contains(['/', '\\']) || matches!(filename, "." | "..") {
            return Err(ApiError::bad("invalid filename"));
        }
        Ok(filename.to_owned())
    }

    async fn accept_file(
        &mut self,
        field: axum::extract::multipart::Field<'_>,
        files: &crate::files::Files,
    ) -> Result<(), ApiError> {
        self.filename = Self::filename(field.file_name())?;
        self.staged = Some(Self::stage_file(field, files).await?);
        Ok(())
    }

    async fn stage_file(
        mut field: axum::extract::multipart::Field<'_>,
        files: &crate::files::Files,
    ) -> Result<crate::files::StagedFile, ApiError> {
        let mut temp = files.stage()?;
        let mut file =
            tokio::fs::File::from_std(temp.file.take().ok_or_else(ApiError::unavailable)?);
        Self::stream_file(&mut field, &mut file, files.max_upload).await?;
        file.sync_all().await.map_err(|_| FileError::Io)?;
        drop(file);
        Ok(temp)
    }

    async fn stream_file(
        field: &mut axum::extract::multipart::Field<'_>,
        file: &mut tokio::fs::File,
        limit: u64,
    ) -> Result<(), ApiError> {
        let mut size = 0u64;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| ApiError::bad("invalid upload chunk"))?
        {
            size = size
                .checked_add(chunk.len() as u64)
                .ok_or(FileError::Limit)?;
            if size > limit {
                return Err(FileError::Limit.into());
            }
            file.write_all(&chunk).await.map_err(|_| FileError::Io)?;
        }
        Ok(())
    }

    async fn publish(self, files: crate::files::Files) -> Result<Value, ApiError> {
        let temp = self
            .staged
            .ok_or_else(|| ApiError::bad("file is required"))?;
        let destination = format!("{}/{}", self.path.trim().trim_matches('/'), self.filename);
        let entry =
            tokio::task::spawn_blocking(move || files.publish(&temp, &destination, self.overwrite))
                .await
                .map_err(|_| ApiError::unavailable())??;
        Ok(json!(entry))
    }
}

async fn file_upload(
    State(state): State<AdminState>,
    form: Multipart,
) -> Result<Json<Value>, ApiError> {
    let upload = UploadFields::from_multipart(form, &state.files).await?;
    let result = upload.publish(state.files.clone()).await?;
    state
        .publish("management.events", "files.uploaded", result.clone())
        .await;
    Ok(Json(result))
}
