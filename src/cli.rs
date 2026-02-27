use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::output::OutputFormat;

#[derive(Parser, Debug)]
#[command(
    name = "limitless-feeds",
    about = "CLI for Limitless feed mapping and feed health",
    version
)]
pub struct Cli {
    /// Output format
    #[arg(long, short, default_value = "table", global = true)]
    pub output: OutputFormat,

    /// Limitless API URL
    #[arg(long, global = true)]
    pub api_url: Option<String>,

    /// Config file path
    #[arg(
        long,
        default_value = "~/.config/limitless-feeds/config.json",
        global = true
    )]
    pub config: String,

    /// HTTP timeout in seconds
    #[arg(long, global = true)]
    pub timeout: Option<u64>,

    /// Verbose logging
    #[arg(long, default_value_t = false, global = true)]
    pub verbose: bool,

    /// Limitless API key (X-API-Key; overrides env/config)
    #[arg(long, env = "LIMITLESS_API_KEY", global = true)]
    pub api_key: Option<String>,

    /// Chainlink Data Streams client ID (overrides env/config)
    #[arg(long, env = "CHAINLINK_DS_CLIENT_ID", global = true)]
    pub chainlink_client_id: Option<String>,

    /// Chainlink Data Streams client secret (overrides env/config)
    #[arg(long, env = "CHAINLINK_DS_CLIENT_SECRET", global = true)]
    pub chainlink_client_secret: Option<String>,

    /// Chainlink Data Streams API key (overrides env/config)
    #[arg(long, env = "CHAINLINK_DS_API_KEY", global = true)]
    pub chainlink_api_key: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Browse markets and their feed mappings
    Markets {
        #[command(subcommand)]
        command: MarketsCommand,
    },
    /// Browse embedded feed catalog
    Feeds {
        #[command(subcommand)]
        command: FeedsCommand,
    },
    /// Feed health smoke checks
    Health {
        #[command(subcommand)]
        command: HealthCommand,
    },
    /// Listen to resolved feed updates and optionally record NDJSON
    Listen(ListenArgs),
    /// Replay recorded feed updates
    Replay(ReplayArgs),
    /// First-run setup wizard for API/config keys
    Setup,
}

#[derive(Subcommand, Debug)]
pub enum MarketsCommand {
    /// List active markets with computed feed mapping
    List(MarketsListArgs),
    /// Get one market with mapping explanation
    Get {
        /// Market slug
        slug: String,
    },
    /// Export machine-readable mapping
    Export {
        /// Output file path
        #[arg(long)]
        out: String,
    },
}

#[derive(Args, Debug)]
pub struct MarketsListArgs {
    #[arg(long, value_enum, default_value = "all")]
    pub asset_class: AssetClassFilter,

    #[arg(long, default_value = "all")]
    pub timeframe: String,

    #[arg(long, value_enum, default_value = "all")]
    pub source: SourceFilter,

    #[arg(long)]
    pub asset: Option<String>,

    #[arg(long, value_enum)]
    pub only: Option<MarketsOnlyFilter>,

    #[arg(long, default_value_t = false)]
    pub all_markets: bool,
}

#[derive(Subcommand, Debug)]
pub enum FeedsCommand {
    /// List catalog feeds
    List(FeedsListArgs),
    /// Get one feed by provider:feed_id
    Get {
        /// feed key, format: provider:feed_id
        feed: String,
    },
}

#[derive(Args, Debug)]
pub struct FeedsListArgs {
    #[arg(long, value_enum)]
    pub provider: Option<ProviderArg>,

    #[arg(long)]
    pub asset: Option<String>,

    #[arg(long)]
    pub symbol: Option<String>,
}


#[derive(Subcommand, Debug)]
pub enum HealthCommand {
    /// Smoke test one or many feeds
    Smoke(HealthSmokeArgs),
}

#[derive(Args, Debug)]
pub struct HealthSmokeArgs {
    /// Market slug target
    #[arg(long)]
    pub market: Option<String>,

    /// Feed provider
    #[arg(long, value_enum)]
    pub provider: Option<ProviderArg>,

    /// Feed ID for direct probe
    #[arg(long)]
    pub feed_id: Option<String>,

    /// Probe all active resolved feeds (optionally filtered by --provider)
    #[arg(long, default_value_t = false)]
    pub active: bool,

    /// Probe duration per feed
    #[arg(long, default_value_t = 15)]
    pub duration: u64,

    /// Worker count for --active mode
    #[arg(long, default_value_t = 10)]
    pub concurrency: usize,

    /// Per-request timeout in seconds (overrides global timeout)
    #[arg(long)]
    pub per_feed_timeout: Option<u64>,
}

#[derive(Args, Debug)]
pub struct ListenArgs {
    /// Market slug target
    #[arg(long)]
    pub market: String,

    /// Run duration in seconds (default: until Ctrl+C)
    #[arg(long)]
    pub duration: Option<u64>,

    /// Stream format
    #[arg(long, value_enum, default_value = "ndjson")]
    pub format: StreamFormat,

    /// Print to stdout
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub stdout: bool,

    /// Optional output file (NDJSON)
    #[arg(long)]
    pub out: Option<String>,
}

#[derive(Args, Debug)]
pub struct ReplayArgs {
    /// NDJSON input file path
    #[arg(long = "in")]
    pub input: String,

    /// Playback speed multiplier (1.0 = realtime)
    #[arg(long, default_value_t = 1.0)]
    pub speed: f64,
}

#[derive(Clone, Debug, ValueEnum)]
pub enum ProviderArg {
    Pyth,
    ChainlinkDs,
    Binance,
}

impl ProviderArg {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pyth => "pyth",
            Self::ChainlinkDs => "chainlink_ds",
            Self::Binance => "binance",
        }
    }
}

#[derive(Clone, Debug, ValueEnum)]
pub enum SourceFilter {
    All,
    Pyth,
    ChainlinkDs,
    Binance,
}

#[derive(Clone, Debug, ValueEnum)]
pub enum AssetClassFilter {
    Crypto,
    Financial,
    All,
}

#[derive(Clone, Debug, ValueEnum)]
pub enum MarketsOnlyFilter {
    Unresolved,
}

#[derive(Clone, Debug, ValueEnum)]
pub enum StreamFormat {
    Ndjson,
    Json,
}
