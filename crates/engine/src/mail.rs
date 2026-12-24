//! The mail that tells a user about the end of a run.

use async_trait::async_trait;
use emaigrator_core::{Account, MailError};

#[async_trait]
pub trait Mailer: Send + Sync {
    async fn send(&self, mail: Mail) -> Result<(), MailError>;
}

#[derive(Clone, Debug)]
pub struct Mail {
    pub to: Account,
    pub subject: String,
    pub text: String,
}
