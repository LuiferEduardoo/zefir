//! Backups in an S3-compatible bucket, over `rusty-s3` (which only signs and
//! parses) and our `reqwest`.
//!
//! Requests are authenticated by signed URLs. Such a URL is a credential for
//! some minutes, so none is ever logged or put in an error, and redirects are
//! never followed.

use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use reqwest::header::{CONTENT_LENGTH, ETAG};
use reqwest::{Client, Method, Response, StatusCode, Url};
use rusty_s3::actions::{
    AbortMultipartUpload, CompleteMultipartUpload, CompleteMultipartUploadResponse,
    CreateMultipartUpload, DeleteObject, GetObject, HeadObject, S3Action, UploadPart,
};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use zefir_domain::BackupId;
use zefir_domain::backup::{BackupKey, S3Access, S3Addressing, StoredObject};
use zefir_domain::ports::{BackupStore, BackupUpload, StoreError, VerifiedBackup};

use super::local::{create_private_dir, create_private_file};
use super::pack::{BATCH_BYTES, Packed, Packer};
use super::verify::{self, TempFile, VerifiedFile};
use super::{ABORT_FREE_BYTES, FreeSpace, blocking, io_error};

/// The size of every part but the last. Some providers require equal sizes.
const PART_BYTES: usize = 16 << 20;

/// The most parts of one upload (an S3 limit).
const MAX_PARTS: usize = 10_000;

/// How long a signed URL is valid: a request must start, not end, within it.
const URL_VALIDITY: Duration = Duration::from_mins(15);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest silence of the server while it answers.
const READ_TIMEOUT: Duration = Duration::from_mins(2);

/// The longest one request may take (16 MiB at 30 KiB/s).
const REQUEST_TIMEOUT: Duration = Duration::from_mins(10);

const ATTEMPTS: u32 = 3;

/// The most of an XML answer that is read.
const MAX_XML_BYTES: usize = 64 * 1024;

/// Requests to one bucket.
struct Remote {
    http: Client,
    bucket: Bucket,
    credentials: Credentials,
    /// The wait before the second attempt; it doubles.
    retry_wait: Duration,
}

/// A [`BackupStore`] in an S3-compatible bucket. A backup is a multipart
/// upload, invisible until it is completed.
#[derive(Clone)]
pub struct S3Store {
    remote: Arc<Remote>,
    spool: PathBuf,
    free: FreeSpace,
}

impl std::fmt::Debug for S3Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Store")
            .field("bucket", &self.remote.bucket.name())
            .finish_non_exhaustive()
    }
}

impl S3Store {
    pub(super) fn new(
        access: &S3Access,
        spool: PathBuf,
        free: FreeSpace,
    ) -> Result<Self, StoreError> {
        Self::build(
            access,
            &access.location.endpoint,
            true,
            Duration::from_secs(2),
            spool,
            free,
        )
    }

    /// A store at a plain HTTP `endpoint`, for tests against a local server.
    /// No configuration reaches it: [`S3Access`] only holds `https` endpoints.
    ///
    /// # Errors
    ///
    /// When the endpoint or the bucket cannot make a URL.
    #[cfg(any(test, feature = "test-support"))]
    pub fn insecure_for_tests(
        access: &S3Access,
        endpoint: &str,
        spool: impl Into<PathBuf>,
    ) -> Result<Self, StoreError> {
        Self::build(
            access,
            endpoint,
            false,
            Duration::from_millis(5),
            spool.into(),
            FreeSpace::system(),
        )
    }

    fn build(
        access: &S3Access,
        endpoint: &str,
        https_only: bool,
        retry_wait: Duration,
        spool: PathBuf,
        free: FreeSpace,
    ) -> Result<Self, StoreError> {
        let location = &access.location;
        let unusable = |_| StoreError::Refused("the endpoint is not a usable URL".to_owned());
        let endpoint: Url = endpoint
            .parse()
            .map_err(|_| StoreError::Refused("the endpoint is not a usable URL".to_owned()))?;
        let style = match location.addressing {
            S3Addressing::Path => UrlStyle::Path,
            S3Addressing::VirtualHost => UrlStyle::VirtualHost,
        };
        let bucket = Bucket::new(
            endpoint,
            style,
            location.bucket.clone(),
            location.region.clone(),
        )
        .map_err(unusable)?;
        let secret = std::str::from_utf8(access.secret_key.expose())
            .map_err(|_| StoreError::Refused("the secret access key is not text".to_owned()))?;
        let http = Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .user_agent(concat!("zefir/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| StoreError::Unavailable(describe(e)))?;
        Ok(Self {
            remote: Arc::new(Remote {
                http,
                bucket,
                credentials: Credentials::new(location.access_key_id.clone(), secret),
                retry_wait,
            }),
            spool,
            free,
        })
    }

    async fn download(&self, object: &StoredObject) -> Result<Box<dyn VerifiedBackup>, StoreError> {
        let path = self.spool.join(BackupId::generate().to_string());
        let (spool, free, file) = (self.spool.clone(), self.free.clone(), path.clone());
        let needed = object.size.saturating_add(ABORT_FREE_BYTES);
        let mut file: File = blocking(move || {
            create_private_dir(&spool)?;
            free.require(&spool, needed)?;
            create_private_file(&file)
        })
        .await?;
        let copy = TempFile(path);
        let remote = &self.remote;
        let action = GetObject::new(
            &remote.bucket,
            Some(&remote.credentials),
            object.key.as_str(),
        );
        // No total timeout: a large backup takes as long as it takes, and the
        // read timeout catches a dead connection.
        let sent = remote
            .http
            .get(action.sign(URL_VALIDITY))
            .send()
            .await
            .map_err(|e| StoreError::Unavailable(describe(e)))?;
        if sent.status() == StatusCode::NOT_FOUND {
            return Err(StoreError::NotFound(object.key.clone()));
        }
        let mut response = accept(sent).await?;
        let mut received = 0_u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| StoreError::Unavailable(describe(e)))?
        {
            received += chunk.len() as u64;
            if received > object.size {
                return Err(StoreError::Damaged(format!(
                    "it has more than {} bytes",
                    object.size
                )));
            }
            file = blocking(move || {
                file.write_all(&chunk)
                    .map_err(|e| io_error("cannot write the downloaded backup", &e))?;
                Ok(file)
            })
            .await?;
        }
        drop(file);
        let object = object.clone();
        blocking(move || {
            verify::check(&copy.0, &object)?;
            Ok(Box::new(VerifiedFile::Copy(copy)) as Box<dyn VerifiedBackup>)
        })
        .await
    }
}

/// The message of a `reqwest` error, without its URL.
fn describe(err: reqwest::Error) -> String {
    let err = err.without_url();
    let mut text = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

/// The `<Code>` of an S3 error, when it looks like one.
fn error_code(body: &str) -> Option<&str> {
    let code = body.split_once("<Code>")?.1.split_once("</Code>")?.0;
    let valid = (1..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric());
    valid.then_some(code)
}

/// The start of a text answer.
async fn text(mut response: Response) -> Result<String, StoreError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| StoreError::Unavailable(describe(e)))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_XML_BYTES {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Passes successful answers and turns the others into errors.
async fn accept(response: Response) -> Result<Response, StoreError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let code = text(response)
        .await
        .ok()
        .and_then(|body| error_code(&body).map(str::to_owned));
    let reason = match &code {
        Some(code) => format!("{code} (HTTP {})", status.as_u16()),
        None => format!("HTTP {}", status.as_u16()),
    };
    if status.is_redirection() {
        return Err(StoreError::Refused(format!(
            "{reason}: it answered with a redirect; check the endpoint, the region and the addressing"
        )));
    }
    let temporary = status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS;
    Err(if temporary {
        StoreError::Unavailable(reason)
    } else {
        StoreError::Refused(reason)
    })
}

impl Remote {
    /// Sends a request up to [`ATTEMPTS`] times while the failure looks
    /// temporary, signing a new URL each time.
    async fn send(
        &self,
        method: &Method,
        url: impl Fn() -> Url + Send + Sync,
        body: &Bytes,
    ) -> Result<Response, StoreError> {
        let mut wait = self.retry_wait;
        let mut attempt = 1;
        loop {
            let sent = self
                .http
                .request(method.clone(), url())
                .timeout(REQUEST_TIMEOUT)
                .body(body.clone())
                .send()
                .await
                .map_err(|e| StoreError::Unavailable(describe(e)));
            let outcome = match sent {
                Ok(response) => accept(response).await,
                Err(err) => Err(err),
            };
            match outcome {
                Err(StoreError::Unavailable(_)) if attempt < ATTEMPTS => {
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                    attempt += 1;
                }
                outcome => return outcome,
            }
        }
    }

    async fn create(&self, key: &BackupKey) -> Result<String, StoreError> {
        let url = || {
            CreateMultipartUpload::new(&self.bucket, Some(&self.credentials), key.as_str())
                .sign(URL_VALIDITY)
        };
        let response = self.send(&Method::POST, url, &Bytes::new()).await?;
        let body = text(response).await?;
        let parsed = CreateMultipartUpload::parse_response(&body)
            .map_err(|_| StoreError::Unavailable("it did not start the upload".to_owned()))?;
        Ok(parsed.upload_id().to_owned())
    }

    async fn upload_part(
        &self,
        key: &BackupKey,
        upload_id: &str,
        number: u16,
        part: &Bytes,
    ) -> Result<String, StoreError> {
        let url = || {
            UploadPart::new(
                &self.bucket,
                Some(&self.credentials),
                key.as_str(),
                number,
                upload_id,
            )
            .sign(URL_VALIDITY)
        };
        let response = self.send(&Method::PUT, url, part).await?;
        response
            .headers()
            .get(ETAG)
            .and_then(|etag| etag.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| StoreError::Unavailable("it did not confirm a part".to_owned()))
    }

    /// Completes an upload. The answer may be lost after the provider did it,
    /// or be a `200` holding an error, so the object itself is what counts.
    async fn complete(
        &self,
        key: &BackupKey,
        upload_id: &str,
        etags: &[String],
        size: u64,
    ) -> Result<(), StoreError> {
        let action = || {
            CompleteMultipartUpload::new(
                &self.bucket,
                Some(&self.credentials),
                key.as_str(),
                upload_id,
                etags.iter().map(String::as_str),
            )
        };
        let body = Bytes::from(action().body());
        let completed = match self
            .send(&Method::POST, || action().sign(URL_VALIDITY), &body)
            .await
        {
            Ok(response) => text(response).await.and_then(|body| {
                CompleteMultipartUploadResponse::parse(&body)
                    .map(drop)
                    .map_err(|_| {
                        StoreError::Unavailable(format!(
                            "it did not complete the upload: {}",
                            error_code(&body).unwrap_or("unexpected answer")
                        ))
                    })
            }),
            Err(err) => Err(err),
        };
        match (self.size(key).await, completed) {
            (Ok(Some(stored)), _) if stored == size => Ok(()),
            (_, Err(err)) | (Err(err), Ok(())) => Err(err),
            (Ok(Some(stored)), Ok(())) => Err(StoreError::Damaged(format!(
                "the destination holds {stored} bytes instead of {size}"
            ))),
            (Ok(None), Ok(())) => Err(StoreError::Damaged(
                "the destination does not hold it after the upload".to_owned(),
            )),
        }
    }

    /// The size of an object, if it exists.
    async fn size(&self, key: &BackupKey) -> Result<Option<u64>, StoreError> {
        let url = || {
            HeadObject::new(&self.bucket, Some(&self.credentials), key.as_str()).sign(URL_VALIDITY)
        };
        match self.send(&Method::HEAD, url, &Bytes::new()).await {
            Ok(response) => Ok(response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|size| size.to_str().ok()?.parse().ok())),
            Err(StoreError::Refused(reason)) if reason == "HTTP 404" => Ok(None),
            Err(err) => Err(err),
        }
    }

    async fn abort(&self, key: &BackupKey, upload_id: &str) -> Result<(), StoreError> {
        let url = || {
            AbortMultipartUpload::new(
                &self.bucket,
                Some(&self.credentials),
                key.as_str(),
                upload_id,
            )
            .sign(URL_VALIDITY)
        };
        gone_is_fine(self.send(&Method::DELETE, url, &Bytes::new()).await)
    }

    async fn delete(&self, key: &BackupKey) -> Result<(), StoreError> {
        let url = || {
            DeleteObject::new(&self.bucket, Some(&self.credentials), key.as_str())
                .sign(URL_VALIDITY)
        };
        gone_is_fine(self.send(&Method::DELETE, url, &Bytes::new()).await)
    }
}

/// Deleting what does not exist is a success; a missing bucket is not.
fn gone_is_fine(outcome: Result<Response, StoreError>) -> Result<(), StoreError> {
    match outcome {
        Ok(_) => Ok(()),
        Err(StoreError::Refused(reason))
            if reason.ends_with("HTTP 404") || reason.starts_with("NoSuch") =>
        {
            if reason.starts_with("NoSuchBucket") {
                Err(StoreError::Refused(reason))
            } else {
                Ok(())
            }
        }
        Err(err) => Err(err),
    }
}

struct S3Upload {
    remote: Arc<Remote>,
    key: BackupKey,
    id: String,
    batch: Vec<u8>,
    /// `None` after a failure.
    packer: Option<Packer<Vec<u8>>>,
    etags: Vec<String>,
}

impl S3Upload {
    /// Compresses the gathered bytes and uploads every full part.
    async fn flush(&mut self) -> Result<(), StoreError> {
        let batch = std::mem::take(&mut self.batch);
        let mut packer = self.packer.take().ok_or_else(broken)?;
        let (packer, parts) = blocking(move || {
            packer
                .push(&batch)
                .map_err(|e| io_error("cannot compress the backup", &e))?;
            let ready = packer.inner_mut();
            let mut parts = Vec::new();
            while ready.len() >= PART_BYTES {
                let rest = ready.split_off(PART_BYTES);
                parts.push(Bytes::from(std::mem::replace(ready, rest)));
            }
            Ok((packer, parts))
        })
        .await?;
        for part in parts {
            self.upload(&part).await?;
        }
        self.packer = Some(packer);
        Ok(())
    }

    async fn upload(&mut self, part: &Bytes) -> Result<(), StoreError> {
        if self.etags.len() >= MAX_PARTS {
            return Err(StoreError::TooLarge(
                "a backup can hold 156 GiB once compressed".to_owned(),
            ));
        }
        let number = u16::try_from(self.etags.len() + 1).map_err(|_| broken())?;
        let etag = self
            .remote
            .upload_part(&self.key, &self.id, number, part)
            .await?;
        self.etags.push(etag);
        Ok(())
    }

    async fn finish(&mut self) -> Result<StoredObject, StoreError> {
        self.flush().await?;
        let packer = self.packer.take().ok_or_else(broken)?;
        let Packed {
            inner: last,
            size,
            sha256,
        } = blocking(move || {
            packer
                .finish()
                .map_err(|e| io_error("cannot compress the backup", &e))
        })
        .await?;
        let mut last = Bytes::from(last);
        while !last.is_empty() {
            let part = last.split_to(last.len().min(PART_BYTES));
            self.upload(&part).await?;
        }
        self.remote
            .complete(&self.key, &self.id, &self.etags, size)
            .await?;
        Ok(StoredObject {
            key: self.key.clone(),
            size,
            sha256,
        })
    }
}

fn broken() -> StoreError {
    StoreError::Io("the backup already failed".to_owned())
}

#[async_trait]
impl BackupUpload for S3Upload {
    fn upload_id(&self) -> Option<String> {
        Some(self.id.clone())
    }

    async fn write(&mut self, chunk: Vec<u8>) -> Result<(), StoreError> {
        self.batch.extend_from_slice(&chunk);
        if self.batch.len() >= BATCH_BYTES {
            self.flush().await?;
        }
        Ok(())
    }

    async fn commit(mut self: Box<Self>) -> Result<StoredObject, StoreError> {
        match self.finish().await {
            Ok(object) => Ok(object),
            Err(err) => {
                // A completed but wrong object must not look like a backup.
                if matches!(err, StoreError::Damaged(_)) {
                    let _ = self.remote.delete(&self.key).await;
                }
                // The caller still knows the upload's id and may try again.
                let _ = self.abort().await;
                Err(err)
            }
        }
    }

    async fn abort(self: Box<Self>) -> Result<(), StoreError> {
        self.remote.abort(&self.key, &self.id).await
    }
}

#[async_trait]
impl BackupStore for S3Store {
    async fn begin(
        &self,
        key: &BackupKey,
        _previous_size: Option<u64>,
    ) -> Result<Box<dyn BackupUpload>, StoreError> {
        let id = self.remote.create(key).await?;
        Ok(Box::new(S3Upload {
            remote: Arc::clone(&self.remote),
            key: key.clone(),
            id,
            batch: Vec::new(),
            packer: Some(Packer::new(Vec::new())),
            etags: Vec::new(),
        }))
    }

    async fn fetch(&self, object: &StoredObject) -> Result<Box<dyn VerifiedBackup>, StoreError> {
        let mut attempt = 1;
        loop {
            match self.download(object).await {
                Err(StoreError::Unavailable(_)) if attempt < ATTEMPTS => {
                    tokio::time::sleep(self.remote.retry_wait * attempt).await;
                    attempt += 1;
                }
                outcome => return outcome,
            }
        }
    }

    async fn delete(&self, key: &BackupKey) -> Result<(), StoreError> {
        self.remote.delete(key).await
    }

    async fn abort_upload(&self, key: &BackupKey, upload_id: &str) -> Result<(), StoreError> {
        self.remote.abort(key, upload_id).await
    }
}

#[cfg(test)]
mod tests;
