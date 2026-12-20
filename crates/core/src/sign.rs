//! AWS Signature Version 4 in the `Authorization` header.
//!
//! rusty-s3 can only sign through the URL, which some servers accept for
//! reading alone: Excloud answers 501 to a presigned PUT, POST or DELETE.

use std::fmt::Write;

use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use rusty_s3::Credentials;
use sha2::{Digest, Sha256};
use ureq::http::Uri;

/// Stands in for the body's hash when the body is streamed.
pub const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

/// Puts the query in the order the signature needs. Sending it in that order
/// too means both sides see the same string.
pub fn sort_query(url: &str) -> String {
    let Some((path, query)) = url.split_once('?') else {
        return url.to_owned();
    };
    let mut pairs: Vec<_> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect();
    pairs.sort_unstable();
    let pairs: Vec<_> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{path}?{}", pairs.join("&"))
}

/// The headers to add to a request. `uri` must already be percent-encoded with
/// its query sorted. `headers` are signed as well, so they must be sent
/// unchanged; their names must be lowercase.
pub fn headers(
    credentials: &Credentials,
    region: &str,
    now: Timestamp,
    method: &str,
    uri: &Uri,
    headers: &[(&'static str, &str)],
    payload: &str,
) -> Vec<(&'static str, String)> {
    let time = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let date = &time[..8];
    let mut added = vec![
        ("x-amz-content-sha256", payload.to_owned()),
        ("x-amz-date", time.clone()),
    ];
    if let Some(token) = credentials.token() {
        added.push(("x-amz-security-token", token.to_owned()));
    }

    let host = uri.authority().map_or("", |a| a.as_str());
    let mut signed = vec![("host", host)];
    signed.extend_from_slice(headers);
    signed.extend(added.iter().map(|(k, v)| (*k, v.as_str())));
    signed.sort_unstable();
    let names: Vec<_> = signed.iter().map(|(name, _)| *name).collect();
    let names = names.join(";");

    // A slash is never escaped in what gets signed, even if it was sent so.
    let path = match uri.path().strip_suffix("%2F") {
        Some(start) => format!("{start}/"),
        None => uri.path().to_owned(),
    };
    let mut request = format!("{method}\n{path}\n{}\n", uri.query().unwrap_or(""));
    for (name, value) in &signed {
        let _ = writeln!(request, "{name}:{}", value.trim());
    }
    let _ = write!(request, "\n{names}\n{payload}");

    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
        sha256(request.as_bytes())
    );
    let mut key = hmac(format!("AWS4{}", credentials.secret()).as_bytes(), date);
    for part in [region, "s3", "aws4_request"] {
        key = hmac(&key, part);
    }
    added.push((
        "authorization",
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={}",
            credentials.key(),
            hex(&hmac(&key, &to_sign))
        ),
    ));
    added
}

pub fn sha256(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hmac(key: &[u8], data: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked examples in AWS's "Signature Calculations for the
    /// Authorization Header" page.
    fn aws(uri: &str, extra: &[(&'static str, &str)]) -> String {
        let credentials = Credentials::new(
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        );
        let now = Timestamp::from_second(1_369_353_600).unwrap();
        let uri = sort_query(uri).parse().unwrap();
        let payload = sha256(b"");
        headers(&credentials, "us-east-1", now, "GET", &uri, extra, &payload)
            .pop()
            .unwrap()
            .1
    }

    #[test]
    fn matches_the_aws_examples() {
        let get = aws(
            "https://examplebucket.s3.amazonaws.com/test.txt",
            &[("range", "bytes=0-9")],
        );
        assert!(get.contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,"));
        assert!(
            get.ends_with("=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
            "{get}"
        );
        let list = aws(
            "https://examplebucket.s3.amazonaws.com/?prefix=J&max-keys=2",
            &[],
        );
        assert!(
            list.ends_with("=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"),
            "{list}"
        );
    }
}
