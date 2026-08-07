use clap::{Parser, Subcommand, ValueEnum};
use utterpipe_openai_http::{
    PROVIDER_NAME, PROVIDER_SLUG, PROVIDER_VENDOR, PROVIDER_VERSION,
    config::{HttpAudioFormat, ProviderOptions, Transport, VoiceOption, validate_voice_options},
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
    /// Validate endpoint policy and local credentials without using the network.
    Doctor {
        #[arg(long)]
        base_url: String,
        #[arg(long, value_enum, default_value_t = TransportArg::LoopbackHttp)]
        transport: TransportArg,
        #[arg(long, value_enum, default_value_t = HttpAudioFormatArg::Wav)]
        http_audio_format: HttpAudioFormatArg,
        #[arg(long)]
        pcm_sample_rate_hz: Option<u32>,
        #[arg(long)]
        pcm_channels: Option<u16>,
        #[arg(long)]
        api_key_env: Option<String>,
        #[arg(long)]
        speed: Option<f64>,
        #[arg(long)]
        instructions: Option<String>,
        /// Explain network probing policy. This never contacts the endpoint in v1.
        #[arg(long)]
        network: bool,
    },
    /// Print a configured voice manifest.
    Voices {
        #[arg(long = "voice", required = true, num_args = 1..)]
        voices: Vec<String>,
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

#[derive(Clone, Copy, Debug, ValueEnum)]
enum HttpAudioFormatArg {
    Wav,
    Pcm,
    Mp3,
    Opus,
    Aac,
    Flac,
}

impl From<HttpAudioFormatArg> for HttpAudioFormat {
    fn from(value: HttpAudioFormatArg) -> Self {
        match value {
            HttpAudioFormatArg::Wav => Self::Wav,
            HttpAudioFormatArg::Pcm => Self::Pcm,
            HttpAudioFormatArg::Mp3 => Self::Mp3,
            HttpAudioFormatArg::Opus => Self::Opus,
            HttpAudioFormatArg::Aac => Self::Aac,
            HttpAudioFormatArg::Flac => Self::Flac,
        }
    }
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
    if code != 0 {
        std::process::exit(code);
    }
}

async fn run() -> Result<(), String> {
    match Cli::parse().command {
        Command::Info => {
            println!("{PROVIDER_NAME}");
            println!("slug: {PROVIDER_SLUG}");
            println!("vendor: {PROVIDER_VENDOR}");
            println!("version: {PROVIDER_VERSION}");
            println!("protocol: utterpipe.tts v1");
            println!("delivery: complete PCM16 WAV or incremental raw PCM16");
            println!("capabilities: synthesis, cancellation, voice catalog");
            Ok(())
        }
        Command::Doctor {
            base_url,
            transport,
            http_audio_format,
            pcm_sample_rate_hz,
            pcm_channels,
            api_key_env,
            speed,
            instructions,
            network,
        } => {
            let options = ProviderOptions {
                base_url,
                transport: transport.into(),
                http_audio_format: http_audio_format.into(),
                pcm_sample_rate_hz,
                pcm_channels,
                api_key_env,
                speed,
                instructions,
                voices: Vec::new(),
            };
            options
                .validate_and_resolve()
                .map_err(|error| error.public_message().to_owned())?;
            println!("ready: local endpoint policy and options are valid");
            if network {
                println!(
                    "warning: protocol v1 defines no portable non-billable network health route; no request was sent"
                );
            }
            Ok(())
        }
        Command::Voices { voices } => {
            let voices = voices
                .into_iter()
                .map(|voice| VoiceOption {
                    id: voice.clone(),
                    name: Some(voice),
                    languages: Vec::new(),
                    description: None,
                })
                .collect::<Vec<_>>();
            validate_voice_options(&voices).map_err(|error| error.public_message().to_owned())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::voice_manifest(&voices, None))
                    .map_err(|_| "could not encode voice catalog".to_owned())?
            );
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
