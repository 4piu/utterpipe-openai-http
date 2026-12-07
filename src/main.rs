use clap::{Parser, Subcommand, ValueEnum};
use utterpipe_openai_http::{
    PROVIDER_NAME, PROVIDER_SLUG, PROVIDER_VENDOR, PROVIDER_VERSION,
    config::{ProviderOptions, Transport},
    protocol,
};

#[derive(Debug, Parser)]
#[command(name = "utterpipe-openai-http", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print provider identity and capabilities.
    Info,
    /// Validate endpoint policy and non-secret options without using the network.
    Doctor {
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        voice: String,
        #[arg(long, value_enum, default_value_t = TransportArg::LoopbackHttp)]
        transport: TransportArg,
        #[arg(long)]
        pcm_sample_rate_hz: Option<u32>,
        #[arg(long)]
        pcm_channels: Option<u16>,
        #[arg(long)]
        speed: Option<f64>,
        #[arg(long)]
        instructions: Option<String>,
        /// Explain network probing policy. This never contacts the endpoint.
        #[arg(long)]
        network: bool,
    },
    /// Run the framed `UtterPipe` protocol.
    Protocol {
        #[arg(long, required = true)]
        stdio: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum TransportArg {
    #[value(name = "loopback_http")]
    LoopbackHttp,
    #[value(name = "remote_https")]
    RemoteHttps,
}

impl From<TransportArg> for Transport {
    fn from(value: TransportArg) -> Self {
        match value {
            TransportArg::LoopbackHttp => Self::LoopbackHttp,
            TransportArg::RemoteHttps => Self::RemoteHttps,
        }
    }
}

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("error: {message}");
            1
        }
    };
    // Exit explicitly: returning would wait for Tokio's blocking stdin
    // reader, so a provider that answered `session.shutdown` would linger
    // until the host closed stdin (v1 §16).
    let _ = std::io::Write::flush(&mut std::io::stdout());
    std::process::exit(code);
}

async fn run() -> Result<(), String> {
    match Cli::parse().command {
        Command::Info => {
            println!("{PROVIDER_NAME}");
            println!("slug: {PROVIDER_SLUG}");
            println!("vendor: {PROVIDER_VENDOR}");
            println!("version: {PROVIDER_VERSION}");
            println!("protocol: utterpipe.tts v1, v2 (draft)");
            println!("delivery: WAV, PCM, MP3, Ogg Opus, AAC, or FLAC");
            println!("capabilities: synthesis, cancellation");
            Ok(())
        }
        Command::Doctor {
            base_url,
            model,
            voice,
            transport,
            pcm_sample_rate_hz,
            pcm_channels,
            speed,
            instructions,
            network,
        } => {
            let options = ProviderOptions {
                base_url,
                model,
                transport: transport.into(),
                pcm_sample_rate_hz,
                pcm_channels,
                api_key: None,
                max_concurrent_requests: None,
            };
            options
                .validate_and_resolve()
                .map_err(|error| error.public_message().to_owned())?;
            utterpipe_openai_http::config::UtteranceOptions {
                voice: Some(voice),
                speed,
                instructions,
            }
            .validate()
            .map_err(|error| error.public_message().to_owned())?;
            println!("ready: local endpoint policy and options are valid");
            if network {
                println!(
                    "warning: UtterPipe defines no portable non-billable network health route; no request was sent"
                );
            }
            Ok(())
        }
        Command::Protocol { stdio } => {
            debug_assert!(stdio);
            protocol::run_stdio()
                .await
                .map_err(|error| error.to_string())
        }
    }
}
