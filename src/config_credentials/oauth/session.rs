use super::protocol::Identity;
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

pub(super) const TTL_SECONDS: i64 = 15 * 60;
const MAX_SESSIONS: usize = 64;
const MAX_SESSION_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
pub(super) struct Session {
    pub id: String,
    pub profile: String,
    pub redirect: String,
    pub issuer: Option<String>,
    pub require_issuer: bool,
    pub resource: String,
    pub token_endpoint: String,
    pub scopes: Vec<String>,
    pub identity: Identity,
    pub verifier: String,
    pub state: String,
    pub created_at: i64,
    pub expires_at: i64,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// All session operations are serialized by the credential store lock, so
// completing a session cannot race another completion or a profile logout.
pub(super) struct Sessions(PathBuf);

impl Sessions {
    pub fn new(credentials: &Path) -> Result<Self> {
        let home = credentials
            .parent()
            .ok_or_else(|| anyhow!("OAuth home directory missing"))?;
        Ok(Self(home.join("oauth_sessions")))
    }

    fn directory(&self, create: bool) -> Result<bool> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if create {
            if let Err(error) = builder.create(&self.0) {
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
        }
        let metadata = match fs::symlink_metadata(&self.0) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir() {
            bail!("OAuth session path is not a directory");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                bail!("OAuth session directory must be private");
            }
        }
        Ok(true)
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            bail!("invalid OAuth session ID");
        }
        Ok(self.0.join(format!("{id}.json")))
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        self.directory(true)?;
        if self.purge(None)? >= MAX_SESSIONS {
            bail!("too many pending OAuth sessions; finish a login or wait for expiry");
        }
        let bytes =
            serde_json::to_vec(session).map_err(|_| anyhow!("could not encode OAuth session"))?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            bail!("OAuth session exceeds size limit");
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.path(&session.id)?)
            .map_err(|e| e.error)?;
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<Session> {
        let path = self.path(id)?;
        if !self.directory(false)? {
            bail!("OAuth session not found");
        }
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| anyhow!("OAuth session not found"))?;
        if !metadata.is_file() || metadata.len() > MAX_SESSION_BYTES {
            bail!("invalid OAuth session file");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                bail!("OAuth session file must be private");
            }
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_SESSION_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            bail!("OAuth session exceeds size limit");
        }
        let session: Session =
            serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid OAuth session file"))?;
        if session.id != id || session.expires_at.saturating_sub(session.created_at) != TTL_SECONDS
        {
            bail!("invalid OAuth session");
        }
        Ok(session)
    }

    pub fn consume(&self, id: &str) -> Result<()> {
        fs::remove_file(self.path(id)?).map_err(|_| anyhow!("could not consume OAuth session"))
    }

    pub fn purge(&self, profile: Option<&str>) -> Result<usize> {
        if !self.directory(false)? {
            return Ok(0);
        }
        let mut remaining = 0;
        let now = Utc::now().timestamp();
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            let filename = entry.file_name();
            let Some(id) = filename
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            let session = self.load(id)?;
            if session.expired(now) || profile == Some(session.profile.as_str()) {
                self.consume(id)?;
            } else {
                remaining += 1;
            }
        }
        Ok(remaining)
    }
}

impl Session {
    pub fn expired(&self, now: i64) -> bool {
        self.created_at > now || self.expires_at <= now
    }

    pub fn authorization_code(&self, input: &str, allow_raw: bool) -> Result<String> {
        let input = input.trim();
        if input.is_empty() || input.len() > 16 * 1024 || input.chars().any(char::is_control) {
            bail!("invalid OAuth authorization response");
        }
        let Ok(callback) = Url::parse(input) else {
            if allow_raw
                && !input.contains([':', '/', '?', '#', '&', '='])
                && !input.chars().any(char::is_whitespace)
            {
                return Ok(input.to_owned());
            }
            bail!("expected a full OAuth callback URL or a raw authorization code");
        };
        let redirect =
            Url::parse(&self.redirect).map_err(|_| anyhow!("invalid OAuth session redirect"))?;
        let mut base = callback.clone();
        base.set_query(None);
        if base != redirect {
            bail!("OAuth callback does not match the session redirect URI");
        }
        let mut code = None;
        let mut state = None;
        let mut issuer = None;
        let mut denied = false;
        for (key, value) in callback.query_pairs() {
            let field = match key.as_ref() {
                "code" => &mut code,
                "state" => &mut state,
                "iss" => &mut issuer,
                "error" => {
                    denied = true;
                    continue;
                }
                _ => continue,
            };
            if field.replace(value.into_owned()).is_some() {
                bail!("duplicate OAuth callback parameters");
            }
        }
        if state.as_deref() != Some(self.state.as_str()) {
            bail!("OAuth callback state does not match the session");
        }
        if self.require_issuer || issuer.is_some() {
            if let Some(expected) = &self.issuer {
                if issuer.as_deref() != Some(expected) {
                    bail!("OAuth callback issuer does not match the session");
                }
            } else {
                bail!("OAuth session has no issuer to validate the callback");
            }
        }
        if denied {
            bail!("OAuth authorization was denied");
        }
        code.filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
            .ok_or_else(|| anyhow!("OAuth callback did not contain a valid authorization code"))
    }
}
