pub mod audio;
pub mod config;
pub mod http;
pub mod protocol;

pub const PROVIDER_SLUG: &str = "openai-http";
pub const PROVIDER_NAME: &str = "OpenAI-compatible HTTP TTS provider";
pub const PROVIDER_VENDOR: &str = "UtterPipe contributors";
pub const PROVIDER_VERSION: &str = env!("CARGO_PKG_VERSION");
