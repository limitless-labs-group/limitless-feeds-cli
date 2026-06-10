use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Pyth,
    ChainlinkDs,
    Binance,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pyth => "pyth",
            Self::ChainlinkDs => "chainlink_ds",
            Self::Binance => "binance",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pyth" => Some(Self::Pyth),
            "chainlink_ds" | "chainlink" | "chainlink-data-streams" | "chainlink_data_streams" => {
                Some(Self::ChainlinkDs)
            }
            "binance" => Some(Self::Binance),
            _ => None,
        }
    }
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedEntry {
    pub provider: Provider,
    pub feed_id: String,
    pub symbol: String,
    pub decimals: i32,
    #[serde(default)]
    pub expected_update_ms: Option<u64>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub binance_symbol: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogFile {
    #[serde(default)]
    pub version: Option<String>,
    pub feeds: Vec<FeedEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverrideEntry {
    pub slug: String,
    pub provider: Provider,
    pub feed_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OverridesFile {
    #[serde(default)]
    pub overrides: Vec<OverrideEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResolutionSource {
    Pyth,
    ChainlinkDs,
    Binance,
    None,
    Manual,
    Internal,
    Unknown,
}

impl ResolutionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pyth => "PYTH",
            Self::ChainlinkDs => "CHAINLINK_DS",
            Self::Binance => "BINANCE",
            Self::None => "NONE",
            Self::Manual => "MANUAL",
            Self::Internal => "INTERNAL",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub fn from_str_lossy(value: Option<&str>) -> Self {
        match value
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase()
            .replace('-', "_")
            .as_str()
        {
            "PYTH" => Self::Pyth,
            "CHAINLINK_DS" | "CHAINLINK_DATA_STREAMS" | "CHAINLINK" => Self::ChainlinkDs,
            "BINANCE" => Self::Binance,
            "NONE" => Self::None,
            "MANUAL" => Self::Manual,
            "INTERNAL" => Self::Internal,
            _ => Self::Unknown,
        }
    }

    pub fn requires_feed(&self) -> bool {
        matches!(self, Self::Pyth | Self::ChainlinkDs | Self::Binance)
    }

    pub fn preferred_provider(&self) -> Option<Provider> {
        match self {
            Self::Pyth => Some(Provider::Pyth),
            Self::ChainlinkDs => Some(Provider::ChainlinkDs),
            Self::Binance => Some(Provider::Binance),
            _ => None,
        }
    }
}

impl std::fmt::Display for ResolutionSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Market {
    pub market_id: Option<String>,
    pub slug: String,
    pub status: String,
    pub asset_class: String,
    pub asset: Option<String>,
    pub timeframe: Option<String>,
    #[serde(default)]
    pub question_price: Option<String>,
    pub deadline: Option<String>,
    pub resolution_source: ResolutionSource,
    pub symbol: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedFeed {
    pub provider: Provider,
    pub feed_id: String,
    pub symbol: String,
    pub decimals: i32,
    #[serde(default)]
    pub expected_update_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MatchConfidence {
    ExactOverride,
    OracleMetadata,
    SymbolMatch,
    HeuristicMatch,
    Unresolved,
}

impl std::fmt::Display for MatchConfidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExactOverride => write!(f, "exact_override"),
            Self::OracleMetadata => write!(f, "oracle_metadata"),
            Self::SymbolMatch => write!(f, "symbol_match"),
            Self::HeuristicMatch => write!(f, "heuristic_match"),
            Self::Unresolved => write!(f, "unresolved"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketResolution {
    pub market_slug: String,
    pub market_id: Option<String>,
    pub title: Option<String>,
    pub status: String,
    pub asset_class: String,
    pub asset: Option<String>,
    pub timeframe: Option<String>,
    #[serde(default)]
    pub question_price: Option<String>,
    pub deadline: Option<String>,
    pub resolution_source: ResolutionSource,
    pub feed: Option<ResolvedFeed>,
    pub confidence: MatchConfidence,
    #[serde(default)]
    pub reason: Option<String>,
}

impl MarketResolution {
    pub fn needs_attention(&self) -> bool {
        self.confidence == MatchConfidence::Unresolved && self.resolution_source.requires_feed()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainlinkSecrets {
    pub client_id: String,
    pub client_secret: String,
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceUpdate {
    pub provider: Provider,
    pub feed_id: String,
    pub symbol: String,
    pub observed_at: DateTime<Utc>,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub sequence: Option<u64>,
    #[serde(default)]
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Warn,
    Fail,
}

impl HealthStatus {
    pub fn severity(&self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Warn => 1,
            Self::Fail => 2,
        }
    }
}

impl std::fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ok => write!(f, "ok"),
            Self::Warn => write!(f, "warn"),
            Self::Fail => write!(f, "fail"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub provider: Provider,
    pub feed_id: String,
    pub symbol: String,
    pub status: HealthStatus,
    pub time_to_first_update_ms: Option<u64>,
    pub update_interval_ms_p50: Option<u64>,
    pub update_interval_ms_p95: Option<u64>,
    pub last_update_age_ms: Option<u64>,
    pub reconnects: u32,
    pub gaps: u32,
    pub out_of_order: u32,
    #[serde(default)]
    pub reason: Option<String>,
}
