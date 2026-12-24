use std::sync::Arc;

use emaigrator_core::Settings;
use emaigrator_engine::{Engine, Mailer, Store};

/// The parts of the program, put together by `emaigrator::build`.
#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub engine: Arc<Engine>,
    pub mailer: Option<Arc<dyn Mailer>>,
    pub settings: Arc<Settings>,
}
