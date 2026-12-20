//! Blocking S3 client. Knows nothing about the UI; call it off the main thread.

use std::{
    fmt,
    io::{self, Read},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rusty_s3::{
    Bucket, Credentials, S3Action, UrlStyle,
    actions::{CreateMultipartUpload, ListObjectsV2},
};
use ureq::{
    Agent, AsSendBody, Body, SendBody,
    http::{Request, Response, Uri},
};

use crate::{config::Connection, sign};

/// Only for rusty-s3's presigning, which `send` replaces: without credentials
/// its actions just build the URL.
const UNUSED: Duration = Duration::from_secs(1);
pub const MIB: u64 = 1024 * 1024;
pub const MAX_COPY_SIZE: u64 = 5 * 1024 * MIB;
/// Drops a plain `/` from the end of object names, so that deleting the folder
/// `a/` would delete the file `a`.
const EXCLOUD_HOST: &str = "buckets.excloud.dev";
const MAX_XML: u64 = 32 * MIB;
const COPY_SOURCE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

#[derive(Debug, Clone)]
pub enum Error {
    Status {
        status: u16,
        code: String,
        message: String,
        /// The region the bucket really is in, if the server told us.
        region: Option<String>,
    },
    Cancelled,
    Other(String),
}

impl Error {
    fn other(e: impl fmt::Display) -> Self {
        Self::Other(e.to_string())
    }
    /// `Watched` readers report cancellation as an IO error.
    pub fn from_io(e: io::Error) -> Self {
        match e.get_ref() {
            Some(inner) if inner.to_string() == CANCELLED => Self::Cancelled,
            _ => Self::other(e),
        }
    }
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status {
                region: Some(region),
                ..
            } => write!(f, "This bucket is in region \"{region}\""),
            Self::Status {
                status,
                code,
                message,
                ..
            } => {
                let hint = match *status {
                    401 | 403 => "Access denied",
                    404 => "Not found",
                    _ => "Server error",
                };
                write!(f, "{hint} (HTTP {status}")?;
                if !code.is_empty() {
                    write!(f, ", {code}")?;
                }
                write!(f, ")")?;
                if !message.is_empty() {
                    write!(f, ": {message}")?;
                }
                Ok(())
            }
            Self::Cancelled => write!(f, "Cancelled"),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);
impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// One row of a listing. The full key is the listed prefix + `name`, plus a
/// trailing `/` for folders; not storing it keeps large listings small.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: Arc<str>,
    pub is_dir: bool,
    pub size: u64,
    /// `YYYYMMDDhhmm` in UTC, or 0 when unknown.
    pub modified: u64,
}

impl Entry {
    pub fn key(&self, prefix: &str) -> String {
        let slash = if self.is_dir { "/" } else { "" };
        format!("{prefix}{}{slash}", self.name)
    }
}

#[derive(Debug)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub key: String,
    pub size: u64,
}

#[derive(Clone)]
pub struct Client {
    bucket: Arc<Bucket>,
    credentials: Option<Arc<Credentials>>,
    agent: Agent,
    escape_last_slash: bool,
}

impl Client {
    pub fn new(c: &Connection) -> Result<Self> {
        let endpoint = c.endpoint.trim();
        let endpoint = if endpoint.contains("://") {
            endpoint.to_owned()
        } else {
            format!("https://{endpoint}")
        };
        if c.bucket.trim().is_empty() {
            return Err(Error::Other("Enter a bucket name".into()));
        }
        let region = match c.region.trim() {
            "" => "us-east-1",
            r => r,
        };
        let style = if c.path_style {
            UrlStyle::Path
        } else {
            UrlStyle::VirtualHost
        };
        let bucket = Bucket::new(
            endpoint
                .parse()
                .map_err(|e| Error::Other(format!("Invalid endpoint: {e}")))?,
            style,
            c.bucket.trim().to_owned(),
            region.to_owned(),
        )
        .map_err(|e| Error::Other(format!("Invalid endpoint or bucket: {e}")))?;

        let credentials = if c.anonymous {
            None
        } else {
            let (key, secret) = (c.access_key.trim(), c.secret_key.trim());
            if key.is_empty() || secret.is_empty() {
                return Err(Error::Other(
                    "Enter an access key and secret key, or tick \"Public bucket\"".into(),
                ));
            }
            Some(Arc::new(match c.session_token.trim() {
                "" => Credentials::new(key, secret),
                token => Credentials::new_with_token(key, secret, token),
            }))
        };

        let agent = Agent::config_builder()
            .http_status_as_error(false)
            // A signature is only valid for the host it was made for.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .timeout_per_write(Some(Duration::from_secs(120)))
            .max_idle_connections(4)
            .build()
            .into();
        let escape_last_slash = bucket.base_url().host_str() == Some(EXCLOUD_HOST);
        Ok(Self {
            escape_last_slash,
            bucket: Arc::new(bucket),
            credentials,
            agent,
        })
    }

    pub fn can_write(&self) -> bool {
        self.credentials.is_some()
    }

    /// Signs and sends a request. All of `headers` are signed. `payload` is the
    /// body when it is in memory; a streamed body is sent without its hash.
    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&'static str, &str)],
        length: Option<u64>,
        payload: Option<&[u8]>,
        body: impl AsSendBody,
    ) -> Result<Response<Body>> {
        let mut url = sign::sort_query(url);
        if self.escape_last_slash {
            url = escape_last_slash(&url, self.bucket.name());
        }
        let uri: Uri = url.parse().map_err(Error::other)?;
        let mut request = Request::builder().method(method).uri(&uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(length) = length {
            request = request.header("content-length", length);
        }
        if let Some(credentials) = &self.credentials {
            let hash = payload.map_or_else(|| sign::UNSIGNED.to_owned(), sign::sha256);
            let region = self.bucket.region();
            let now = jiff::Timestamp::now();
            for (name, value) in
                sign::headers(credentials, region, now, method, &uri, headers, &hash)
            {
                request = request.header(name, value);
            }
        }
        ok(self.agent.run(request.body(body).map_err(Error::other)?))
    }

    /// A request without a body.
    fn call(
        &self,
        method: &str,
        url: &str,
        headers: &[(&'static str, &str)],
    ) -> Result<Response<Body>> {
        self.send(method, url, headers, None, Some(b""), ())
    }

    pub fn list(&self, prefix: &str, token: Option<&str>) -> Result<Page> {
        let (objects, dirs, next) = self.list_raw(prefix, true, 1000, token)?;
        let mut entries = Vec::with_capacity(objects.len() + dirs.len());
        for dir in dirs {
            let name = dir.strip_prefix(prefix).unwrap_or(&dir);
            entries.push(Entry {
                name: name.strip_suffix('/').unwrap_or(name).into(),
                is_dir: true,
                size: 0,
                modified: 0,
            });
        }
        for (object, modified) in objects {
            let name = object.key.strip_prefix(prefix).unwrap_or(&object.key);
            // The folder's own placeholder object.
            if name.is_empty() {
                continue;
            }
            entries.push(Entry {
                name: name.into(),
                is_dir: false,
                size: object.size,
                modified: compact_time(&modified),
            });
        }
        Ok(Page { entries, next })
    }

    /// Cheapest request proving that the bucket can be listed.
    pub fn test(&self) -> Result<()> {
        self.list_raw("", true, 1, None).map(drop)
    }

    /// Every object under `prefix`, at any depth.
    pub fn list_all(&self, prefix: &str, cancel: &Cancel) -> Result<Vec<Object>> {
        let mut all = Vec::new();
        let mut token = None;
        loop {
            cancel.check()?;
            let (objects, _, next) = self.list_raw(prefix, false, 1000, token.as_deref())?;
            all.extend(objects.into_iter().map(|(object, _)| object));
            if next.is_none() {
                return Ok(all);
            }
            token = next;
        }
    }

    pub fn prefix_exists(&self, prefix: &str) -> Result<bool> {
        Ok(!self.list_raw(prefix, false, 1, None)?.0.is_empty())
    }

    #[allow(clippy::type_complexity)]
    fn list_raw(
        &self,
        prefix: &str,
        by_folder: bool,
        max: usize,
        token: Option<&str>,
    ) -> Result<(Vec<(Object, String)>, Vec<String>, Option<String>)> {
        let mut action = self.bucket.list_objects_v2(None);
        action.with_max_keys(max);
        if !prefix.is_empty() {
            action.with_prefix(prefix);
        }
        if by_folder {
            action.with_delimiter("/");
        }
        if let Some(token) = token {
            action.with_continuation_token(token);
        }
        let url = action.sign(UNUSED);
        let xml = text(self.call("GET", url.as_str(), &[])?)?;
        let list = ListObjectsV2::parse_response(&xml).map_err(|_| {
            Error::Other(
                "The server's reply was not an S3 listing. Check the endpoint and path style."
                    .into(),
            )
        })?;
        let next = list.next_continuation_token.filter(|t| !t.is_empty());
        if next.is_some() && next.as_deref() == token {
            return Err(Error::Other(
                "The server returned the same page twice".into(),
            ));
        }
        Ok((
            list.contents
                .into_iter()
                .map(|o| {
                    (
                        Object {
                            key: o.key,
                            size: o.size.unwrap_or(0),
                        },
                        o.last_modified.unwrap_or_default(),
                    )
                })
                .collect(),
            list.common_prefixes.into_iter().map(|p| p.prefix).collect(),
            next,
        ))
    }

    /// Size of an object, or `None` if it does not exist.
    pub fn head(&self, key: &str) -> Result<Option<u64>> {
        check_key(key)?;
        let url = self.bucket.head_object(None, key).sign(UNUSED);
        match self.call("HEAD", url.as_str(), &[]) {
            Ok(r) => Ok(Some(content_length(&r).unwrap_or(0))),
            Err(e) if e.status() == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Opens an object for reading, limited to the first `first` bytes if set.
    /// Returns the length of the body, when known.
    pub fn get(&self, key: &str, first: Option<u64>) -> Result<(impl Read + use<>, Option<u64>)> {
        check_key(key)?;
        let url = self.bucket.get_object(None, key).sign(UNUSED);
        let range = first.map(|n| format!("bytes=0-{}", n.max(1) - 1));
        let range: Vec<_> = range.iter().map(|r| ("range", r.as_str())).collect();
        let response = match self.call("GET", url.as_str(), &range) {
            // A range on an empty object can't be satisfied. Excloud says 502.
            Err(e) if first.is_some() && matches!(e.status(), Some(416 | 502)) => {
                self.call("GET", url.as_str(), &[])?
            }
            other => other?,
        };
        let length = content_length(&response);
        // Servers may ignore the range header, hence the `take`.
        let reader = response
            .into_body()
            .into_reader()
            .take(first.unwrap_or(u64::MAX));
        Ok((reader, length))
    }

    pub fn put(&self, key: &str, body: &mut dyn Read, len: u64, mime: &str) -> Result<()> {
        check_key(key)?;
        let url = self.bucket.put_object(None, key).sign(UNUSED);
        text(self.send(
            "PUT",
            url.as_str(),
            &[("content-type", mime)],
            Some(len),
            (len == 0).then_some(b""),
            SendBody::from_reader(&mut body.take(len)),
        )?)
        .map(drop)
    }

    pub fn create_folder(&self, prefix: &str) -> Result<()> {
        self.put(prefix, &mut io::empty(), 0, "application/x-directory")
    }

    /// Creates a folder, unless something is already in it.
    pub fn new_folder(&self, prefix: &str) -> Result<()> {
        if self.prefix_exists(prefix)? {
            return Err(Error::Other("That folder already exists".into()));
        }
        self.create_folder(prefix)
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        check_key(key)?;
        let url = self.bucket.delete_object(None, key).sign(UNUSED);
        text(self.call("DELETE", url.as_str(), &[])?).map(drop)
    }

    pub fn multipart_create(&self, key: &str, mime: &str) -> Result<String> {
        check_key(key)?;
        let url = self.bucket.create_multipart_upload(None, key).sign(UNUSED);
        let xml = text(self.send(
            "POST",
            url.as_str(),
            &[("content-type", mime)],
            Some(0),
            Some(b""),
            &[][..],
        )?)?;
        let parsed = CreateMultipartUpload::parse_response(&xml).map_err(Error::other)?;
        Ok(parsed.upload_id().to_owned())
    }

    pub fn multipart_part(
        &self,
        key: &str,
        upload: &str,
        number: u16,
        body: &mut dyn Read,
        len: u64,
    ) -> Result<String> {
        let url = self
            .bucket
            .upload_part(None, key, number, upload)
            .sign(UNUSED);
        let response = self.send(
            "PUT",
            url.as_str(),
            &[],
            Some(len),
            None,
            SendBody::from_reader(&mut body.take(len)),
        )?;
        response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| Error::Other("The server returned no ETag for a part".into()))
    }

    pub fn multipart_complete(&self, key: &str, upload: &str, etags: &[String]) -> Result<()> {
        let action = self.bucket.complete_multipart_upload(
            None,
            key,
            upload,
            etags.iter().map(String::as_str),
        );
        let url = action.sign(UNUSED);
        let body = action.body();
        text(self.send(
            "POST",
            url.as_str(),
            &[("content-type", "application/xml")],
            Some(body.len() as u64),
            Some(body.as_bytes()),
            body.as_str(),
        )?)
        .map(drop)
    }

    pub fn multipart_abort(&self, key: &str, upload: &str) -> Result<()> {
        let url = self
            .bucket
            .abort_multipart_upload(None, key, upload)
            .sign(UNUSED);
        text(self.call("DELETE", url.as_str(), &[])?).map(drop)
    }

    /// Server-side copy. `PutObject` with a signed `x-amz-copy-source` header
    /// *is* CopyObject, which rusty-s3 has no action for.
    fn copy(&self, from: &str, to: &str) -> Result<()> {
        check_key(from)?;
        check_key(to)?;
        let source = copy_source(self.bucket.name(), from);
        let url = self.bucket.put_object(None, to).sign(UNUSED);
        text(self.send(
            "PUT",
            url.as_str(),
            &[("x-amz-copy-source", &source)],
            Some(0),
            Some(b""),
            &[][..],
        )?)
        .map(drop)
    }

    /// Objects behind a list of keys, expanding folders (keys ending in `/`).
    pub fn expand(&self, keys: &[String], cancel: &Cancel) -> Result<Vec<String>> {
        let mut all = Vec::new();
        for key in keys {
            if key.ends_with('/') {
                all.extend(self.list_all(key, cancel)?.into_iter().map(|o| o.key));
            } else {
                all.push(key.clone());
            }
        }
        Ok(all)
    }

    pub fn delete_many(
        &self,
        keys: &[String],
        cancel: &Cancel,
        progress: &dyn Fn(usize, usize),
    ) -> Result<()> {
        for (done, key) in keys.iter().enumerate() {
            let step = cancel.check().and_then(|()| self.delete(key));
            step.map_err(|e| {
                Error::Other(format!("{e}. Deleted {done} of {} objects.", keys.len()))
            })?;
            progress(done + 1, keys.len());
        }
        Ok(())
    }

    /// Renames objects or folders (both keys ending in `/`). Nothing is
    /// deleted until every copy exists with the right size.
    pub fn rename(
        &self,
        moves: &[(String, String)],
        cancel: &Cancel,
        progress: &dyn Fn(usize, usize),
    ) -> Result<()> {
        let mut plan: Vec<(String, String, u64)> = Vec::new();
        for (from, to) in moves {
            if from == to {
                return Err(Error::Other("Source and destination are the same".into()));
            }
            if from.ends_with('/') {
                if to.starts_with(from.as_str()) {
                    return Err(Error::Other("A folder can't be moved into itself".into()));
                }
                if self.prefix_exists(to)? {
                    return Err(Error::Other(format!("\"{to}\" already exists")));
                }
                for object in self.list_all(from, cancel)? {
                    let target = format!("{to}{}", &object.key[from.len()..]);
                    plan.push((object.key, target, object.size));
                }
            } else {
                if self.head(to)?.is_some() {
                    return Err(Error::Other(format!("\"{to}\" already exists")));
                }
                let size = self
                    .head(from)?
                    .ok_or_else(|| Error::Other(format!("\"{from}\" no longer exists")))?;
                plan.push((from.clone(), to.clone(), size));
            }
        }
        for (from, to, size) in &plan {
            check_key(from)?;
            check_key(to)?;
            if *size > MAX_COPY_SIZE {
                return Err(Error::Other(format!(
                    "\"{from}\" is over 5 GiB, which can't be renamed yet"
                )));
            }
        }

        let total = plan.len() * 2;
        for (done, (from, to, size)) in plan.iter().enumerate() {
            let step = (|| {
                cancel.check()?;
                self.copy(from, to)?;
                match self.head(to)? {
                    Some(n) if n == *size => Ok(()),
                    _ => Err(Error::Other(format!(
                        "the copy of \"{from}\" is incomplete"
                    ))),
                }
            })();
            step.map_err(|e| {
                Error::Other(format!(
                    "{e}. The originals are untouched; up to {} copies may exist at the destination.",
                    done + 1
                ))
            })?;
            progress(done + 1, total);
        }
        // Past this point stopping would leave duplicates, so cancel is ignored.
        let mut failed = Vec::new();
        for (done, (from, _, _)) in plan.iter().enumerate() {
            if let Err(e) = self.delete(from) {
                failed.push(format!("{from} ({e})"));
            }
            progress(plan.len() + done + 1, total);
        }
        match failed.first() {
            None => Ok(()),
            Some(first) => Err(Error::Other(format!(
                "Everything was copied, but {} originals could not be deleted: {first}",
                failed.len()
            ))),
        }
    }
}

/// URL parsing collapses `.` and `..` even when escaped, so a request for
/// `a/../b` would silently act on `b`.
pub fn check_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(Error::Other("The object name is empty".into()));
    }
    if key.split('/').any(|s| s == "." || s == "..") {
        return Err(Error::Other(format!(
            "\"{key}\" contains a \".\" or \"..\" segment, which can't be addressed safely"
        )));
    }
    Ok(())
}

/// Sends the `/` that ends an object's name as `%2F`. The bucket's own URL,
/// which also ends in `/`, stays as it is.
fn escape_last_slash(url: &str, bucket: &str) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let is_bucket = path
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .is_none_or(|(_, path)| path.strip_suffix('/').unwrap_or(path) == bucket);
    match path.strip_suffix('/') {
        Some(start) if !is_bucket && query.is_empty() => format!("{start}%2F"),
        Some(start) if !is_bucket => format!("{start}%2F?{query}"),
        _ => url.to_owned(),
    }
}

fn copy_source(bucket: &str, key: &str) -> String {
    format!("/{bucket}/{}", utf8_percent_encode(key, COPY_SOURCE))
}

fn content_length(r: &Response<Body>) -> Option<u64> {
    r.headers()
        .get("content-length")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

fn compact_time(s: &str) -> u64 {
    let digits: String = s.chars().filter(char::is_ascii_digit).take(12).collect();
    if digits.len() == 12 {
        digits.parse().unwrap_or(0)
    } else {
        0
    }
}

fn ok(result: std::result::Result<Response<Body>, ureq::Error>) -> Result<Response<Body>> {
    let response = result.map_err(|e| match e {
        ureq::Error::Io(e) => Error::from_io(e),
        e => Error::other(e),
    })?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let region = response
        .headers()
        .get("x-amz-bucket-region")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut body = String::new();
    let _ = response
        .into_body()
        .into_reader()
        .take(64 * 1024)
        .read_to_string(&mut body);
    let code = tag(&body, "Code");
    let wrong_region = matches!(status, 301 | 307 | 400)
        && (status != 400
            || code == "AuthorizationHeaderMalformed"
            || code == "AuthorizationQueryParametersError");
    Err(Error::Status {
        status,
        region: region.filter(|_| wrong_region),
        message: tag(&body, "Message"),
        code,
    })
}

/// Reads an XML reply. CopyObject and CompleteMultipartUpload can report a
/// failure inside a 200 response.
fn text(response: Response<Body>) -> Result<String> {
    let status = response.status().as_u16();
    let mut body = String::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_XML)
        .read_to_string(&mut body)
        .map_err(Error::other)?;
    if body.contains("<Error>")
        && !tag(&body, "Code").is_empty()
        && !body.contains("<ListBucketResult")
    {
        return Err(Error::Status {
            status,
            code: tag(&body, "Code"),
            message: tag(&body, "Message"),
            region: None,
        });
    }
    Ok(body)
}

fn tag(xml: &str, name: &str) -> String {
    let inner = || {
        let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
        let len = xml[start..].find(&format!("</{name}>"))?;
        Some(xml[start..start + len].chars().take(300).collect())
    };
    inner().unwrap_or_default()
}

const CANCELLED: &str = "quioa: cancelled";

/// Reader that reports progress and stops when cancelled.
pub struct Watched<'a, R> {
    pub inner: R,
    pub cancel: &'a Cancel,
    pub progress: &'a dyn Fn(u64),
}
impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, CANCELLED));
        }
        let n = self.inner.read(buf)?;
        (self.progress)(n as u64);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_encoded() {
        assert_eq!(
            copy_source("b", "a b/c+d/é?.txt"),
            "/b/a%20b/c%2Bd/%C3%A9%3F.txt"
        );
        let client = Client::new(&Connection {
            endpoint: "example.com".into(),
            bucket: "b".into(),
            path_style: true,
            anonymous: true,
            ..Default::default()
        })
        .unwrap();
        let url = client.bucket.object_url("a b/c+d/é?#.txt");
        assert_eq!(url.host_str(), Some("example.com"));
        assert!(url.query().is_none() && url.fragment().is_none());
        assert!(url.path().starts_with("/b/a%20b/c"), "{url}");
    }

    #[test]
    fn last_slash_is_escaped_for_objects_only() {
        for (url, expected) in [
            ("https://h/b/a/", "https://h/b/a%2F"),
            ("https://h/b/a/?x=/", "https://h/b/a%2F?x=/"),
            ("https://h/b//", "https://h/b/%2F"),
            ("https://h/b/a", "https://h/b/a"),
            ("https://h/b/?prefix=a", "https://h/b/?prefix=a"),
            ("https://h/b", "https://h/b"),
        ] {
            assert_eq!(escape_last_slash(url, "b"), expected);
        }
    }

    #[test]
    fn dot_segments_are_refused() {
        for bad in ["", "..", "a/../b", "./a", "a/."] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
        for good in ["a..b", "...", "a/.hidden", "a//b", "dir/"] {
            assert!(check_key(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn missing_credentials_are_an_error_not_anonymous() {
        let c = Connection {
            endpoint: "https://x.test".into(),
            bucket: "b".into(),
            ..Default::default()
        };
        assert!(Client::new(&c).is_err());
    }

    #[test]
    fn times_compact() {
        assert_eq!(compact_time("2026-12-20T03:04:05.000Z"), 202612200304);
        assert_eq!(compact_time("junk"), 0);
    }
}
