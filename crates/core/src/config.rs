//! Saved connections. Secrets live in this file, so it is only ever created
//! with mode 0600 and is replaced atomically.

use std::{
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub name: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub path_style: bool,
    /// Send unsigned requests (public buckets).
    pub anonymous: bool,
    pub access_key: String,
    pub secret_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session_token: String,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.name)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("path_style", &self.path_style)
            .field("anonymous", &self.anonymous)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, rename = "connection")]
    pub connections: Vec<Connection>,
}

impl Config {
    pub fn default_path() -> Result<PathBuf> {
        let dir = dirs::config_dir().context("no config directory for this user")?;
        Ok(adopt_old_folder(&dir)?.join("connections.toml"))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        // The toml error quotes the offending line, which may be a secret.
        toml::from_str(&text).map_err(|e| {
            let line = e
                .span()
                .map_or(0, |s| text[..s.start.min(text.len())].lines().count());
            anyhow::anyhow!("{} is not valid (near line {line})", path.display())
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("config path has no parent")?;
        fs::create_dir_all(dir)?;
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let _ = fs::remove_file(&tmp);

        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

        let result = (|| {
            let mut file = options.open(&tmp)?;
            file.write_all(toml::to_string_pretty(self)?.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            anyhow::Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.with_context(|| format!("saving {}", path.display()))
    }
}

/// The app used to be called rusty-buck. Moves its folder, rather than copying
/// it, so that no second file with keys stays behind.
fn adopt_old_folder(config_dir: &Path) -> Result<PathBuf> {
    let (old, new) = (config_dir.join("rusty-buck"), config_dir.join("quioa"));
    if !new.exists() && old.exists() {
        fs::rename(&old, &new)
            .with_context(|| format!("moving {} to {}", old.display(), new.display()))?;
    }
    Ok(new)
}

/// Regional AWS endpoints contain the region; other endpoints stay as they are.
pub fn aws_endpoint(endpoint: &str, region: &str) -> String {
    if endpoint.trim_end_matches('/').ends_with(".amazonaws.com") {
        format!("https://s3.{region}.amazonaws.com")
    } else {
        endpoint.to_owned()
    }
}

/// The endpoint to use after the region was edited. Only the plain form
/// `https://s3.<region>.amazonaws.com` changes: special AWS endpoints (dual
/// stack, FIPS, private links) were typed on purpose.
pub fn follow_region(endpoint: &str, region: &str) -> Option<String> {
    let old = endpoint
        .trim_end_matches('/')
        .strip_prefix("https://s3.")?
        .strip_suffix(".amazonaws.com")?;
    let plain = |r: &str| {
        !r.is_empty()
            && r.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    (plain(old) && plain(region) && old != region)
        .then(|| format!("https://s3.{region}.amazonaws.com"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_aws_endpoints_follow_the_region() {
        let aws = "https://s3.us-east-1.amazonaws.com";
        assert_eq!(
            follow_region(aws, "eu-west-1").as_deref(),
            Some("https://s3.eu-west-1.amazonaws.com")
        );
        assert_eq!(follow_region(aws, "us-east-1"), None);
        assert_eq!(follow_region(aws, ""), None);
        assert_eq!(follow_region(aws, "evil.example/"), None);
        let dual = "https://s3.dualstack.us-east-1.amazonaws.com";
        assert_eq!(follow_region(dual, "eu-west-1"), None);
        assert_eq!(follow_region("https://s3.example.com", "eu-west-1"), None);
    }

    fn sample() -> Config {
        Config {
            connections: vec![Connection {
                name: "a".into(),
                secret_key: "hunter2".into(),
                access_key: "AKID".into(),
                ..Default::default()
            }],
        }
    }

    #[test]
    fn round_trips_with_private_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/connections.toml");
        assert!(Config::load(&path).unwrap().connections.is_empty());
        sample().save(&path).unwrap();
        // A loosened file is tightened again by the next save.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            sample().save(&path).unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            Config::load(&path).unwrap().connections,
            sample().connections
        );
    }

    #[test]
    fn the_old_folder_is_moved_once() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("rusty-buck/connections.toml");
        let new = dir.path().join("quioa/connections.toml");
        adopt_old_folder(dir.path()).unwrap();
        assert!(!new.exists());

        sample().save(&old).unwrap();
        adopt_old_folder(dir.path()).unwrap();
        assert!(!old.exists());
        assert_eq!(
            Config::load(&new).unwrap().connections,
            sample().connections
        );

        // Never replaces what the new name already has.
        Config::default().save(&old).unwrap();
        adopt_old_folder(dir.path()).unwrap();
        assert!(old.exists());
        assert_eq!(Config::load(&new).unwrap().connections.len(), 1);
    }

    #[test]
    fn secrets_stay_out_of_debug_and_errors() {
        let debug = format!("{:?}", sample());
        assert!(!debug.contains("hunter2") && !debug.contains("AKID"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        fs::write(&path, "[[connection]]\nsecret_key = \"hunter2\" oops\n").unwrap();
        assert!(!format!("{:?}", Config::load(&path).unwrap_err()).contains("hunter2"));
    }
}
