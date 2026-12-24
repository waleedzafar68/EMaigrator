//! Secrets at rest. The envelope itself is task 03.3.

use async_trait::async_trait;
use zeroize::Zeroizing;

#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    #[error("{0}")]
    Config(String),
    #[error("cannot open the envelope")]
    Broken,
    #[error("key service unavailable")]
    Unavailable,
}

#[async_trait]
pub trait KeyWrapper: Send + Sync {
    /// 1 to 64 ASCII characters. Local key: first 16 hex characters of sha256(key).
    fn key_id(&self) -> &str;
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError>;
    async fn unwrap(
        &self,
        key_id: &str,
        wrapped: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, SecretError>;
}
