//! Shared immutable image input; cloning a request does not copy its base64 body.
use std::{fmt, ops::Deref, sync::Arc};

use base64::Engine as _;
use serde::{Serialize, Serializer};

#[derive(Clone)]
pub struct ProviderImageData(Arc<String>);

impl ProviderImageData {
    pub fn data_url(&self, media_type: &str) -> anyhow::Result<String> {
        Ok(format!("data:{media_type};base64,{self}"))
    }

    pub fn encode(bytes: &[u8]) -> Self {
        Self(Arc::new(
            base64::engine::general_purpose::STANDARD.encode(bytes),
        ))
    }
}

impl From<String> for ProviderImageData {
    fn from(encoded: String) -> Self {
        Self(Arc::new(encoded))
    }
}

impl Deref for ProviderImageData {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderImageData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

impl fmt::Debug for ProviderImageData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderImageData")
            .field("encoded_bytes", &self.len())
            .finish_non_exhaustive()
    }
}

impl Serialize for ProviderImageData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self)
    }
}
