pub mod config;
pub mod i18n;
pub mod logging;
pub mod pad;
pub mod policy;
pub mod redact;
pub mod runinfo;
pub mod switch;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
