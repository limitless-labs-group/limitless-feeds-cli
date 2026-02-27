use anyhow::{anyhow, Context, Result};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::models::{Market, ResolutionSource};

#[derive(Clone)]
struct CacheEntry {
    fetched_at: Instant,
    markets: Vec<Market>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MarketFetchScope {
    All,
    FeedOnly,
}

impl MarketFetchScope {
    fn cache_key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::FeedOnly => "feed_only",
        }
    }

    fn feed_only(self) -> bool {
        matches!(self, Self::FeedOnly)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskCacheEntry {
    fetched_at_ms: u64,
    markets: Vec<Market>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DiskCache {
    #[serde(default)]
    entries: HashMap<String, DiskCacheEntry>,
}

pub struct MarketsApiClient {
    base_url: String,
    timeout: Duration,
    cache_ttl: Duration,
    client: Client,
    cache: HashMap<String, CacheEntry>,
    cache_path: Option<PathBuf>,
}

impl MarketsApiClient {
    pub fn new(
        base_url: String,
        timeout: Duration,
        cache_ttl: Duration,
        api_key: Option<&str>,
        cache_path: Option<PathBuf>,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();
        if let Some(key) = api_key {
            headers.insert(
                "X-API-Key",
                HeaderValue::from_str(key).context("invalid LIMITLESS_API_KEY format")?,
            );
        }

        let client = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .timeout(timeout)
            .build()
            .context("failed to build HTTP client")?;

        Ok(Self {
            base_url,
            timeout,
            cache_ttl,
            client,
            cache: HashMap::new(),
            cache_path,
        })
    }

    pub fn fetch_markets(&mut self) -> Result<Vec<Market>> {
        self.fetch_markets_scoped(MarketFetchScope::All)
    }

    pub fn fetch_feed_markets(&mut self) -> Result<Vec<Market>> {
        self.fetch_markets_scoped(MarketFetchScope::FeedOnly)
    }

    pub fn fetch_market_by_slug(&self, slug: &str) -> Result<Market> {
        let url = format!("{}/markets/{}", self.base_url.trim_end_matches('/'), slug);
        let response = self.client.get(url).send().with_context(|| {
            format!(
                "failed to fetch /markets/{slug} from API within {}s timeout",
                self.timeout.as_secs()
            )
        })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(anyhow!(
                "HTTP {} while requesting /markets/{}: {}",
                status.as_u16(),
                slug,
                body
            ));
        }

        let value = response
            .json::<Value>()
            .context("failed to parse market response JSON")?;

        parse_market(&value).ok_or_else(|| anyhow!("unexpected /markets/{slug} response shape"))
    }

    fn fetch_markets_scoped(&mut self, scope: MarketFetchScope) -> Result<Vec<Market>> {
        let cache_key = scope.cache_key().to_string();

        if let Some(cache) = self.cache.get(&cache_key) {
            if cache.fetched_at.elapsed() <= self.cache_ttl {
                return Ok(cache.markets.clone());
            }
        }

        if let Some(markets) = self.try_read_disk_cache_entry(&cache_key) {
            self.cache.insert(
                cache_key.clone(),
                CacheEntry {
                    fetched_at: Instant::now(),
                    markets: markets.clone(),
                },
            );
            return Ok(markets);
        }

        let mut endpoint_errors: Vec<String> = Vec::new();
        match self.fetch_markets_from_active(scope) {
            Ok(markets) => {
                self.cache.insert(
                    cache_key.clone(),
                    CacheEntry {
                        fetched_at: Instant::now(),
                        markets: markets.clone(),
                    },
                );
                self.write_disk_cache_entry(&cache_key, &markets);
                return Ok(markets);
            }
            Err(err) => endpoint_errors.push(format!("GET /markets/active (paginated): {err}")),
        }

        match self.fetch_markets_from_active_slugs(scope) {
            Ok(markets) => {
                self.cache.insert(
                    cache_key.clone(),
                    CacheEntry {
                        fetched_at: Instant::now(),
                        markets: markets.clone(),
                    },
                );
                self.write_disk_cache_entry(&cache_key, &markets);
                return Ok(markets);
            }
            Err(err) => endpoint_errors.push(format!(
                "GET /markets/active/slugs + GET /markets/:slug: {err}"
            )),
        }

        match self.fetch_markets_from_legacy(scope) {
            Ok(markets) => {
                self.cache.insert(
                    cache_key.clone(),
                    CacheEntry {
                        fetched_at: Instant::now(),
                        markets: markets.clone(),
                    },
                );
                self.write_disk_cache_entry(&cache_key, &markets);
                return Ok(markets);
            }
            Err(err) => endpoint_errors.push(format!("GET /markets: {err}")),
        }

        Err(anyhow!(
            "markets API returned non-success status for known endpoints (/markets/active, /markets). \
If your environment requires auth, set LIMITLESS_API_KEY or pass --api-key. Endpoint errors: {}",
            endpoint_errors.join(" | ")
        ))
    }

    fn fetch_markets_from_active(&self, scope: MarketFetchScope) -> Result<Vec<Market>> {
        self.fetch_markets_from_endpoint("/markets/active", true, scope)
    }

    fn fetch_markets_from_legacy(&self, scope: MarketFetchScope) -> Result<Vec<Market>> {
        self.fetch_markets_from_endpoint("/markets", false, scope)
    }

    fn fetch_markets_from_endpoint(
        &self,
        path: &str,
        paginated: bool,
        scope: MarketFetchScope,
    ) -> Result<Vec<Market>> {
        const ACTIVE_LIMIT: u32 = 25;
        let mut page: u32 = 1;
        let mut parsed: Vec<Market> = Vec::new();
        let mut page_guard: usize = 0;

        loop {
            page_guard += 1;
            if page_guard > 200 {
                return Err(anyhow!("aborting markets pagination after 200 pages"));
            }

            let url = format!("{}{}", self.base_url.trim_end_matches('/'), path);
            let mut req = self.client.get(url);
            if paginated {
                req = req.query(&[("page", page), ("limit", ACTIVE_LIMIT)]);
            }
            if scope.feed_only() {
                req = req.query(&[("automationType", "lumy")]);
            }

            let response = req.send().with_context(|| {
                format!(
                    "failed to fetch {} from API within {}s timeout",
                    path,
                    self.timeout.as_secs()
                )
            })?;

            let status = response.status();
            if !status.is_success() {
                let body = response.text().unwrap_or_default();
                return Err(anyhow!(
                    "HTTP {} while requesting {}: {}",
                    status.as_u16(),
                    path,
                    body
                ));
            }

            let value = response
                .json::<Value>()
                .context("failed to parse markets API response JSON")?;

            let items = extract_market_items(&value)?;
            let items_count = items.len();
            for item in items {
                if let Some(market) = parse_market(item) {
                    parsed.push(market);
                }
            }

            if !paginated {
                break;
            }

            if let Some(next_page) = extract_next_page(&value) {
                if next_page <= page {
                    break;
                }
                page = next_page;
                continue;
            }

            if let Some(total_count) = extract_total_count(&value) {
                if parsed.len() >= total_count || items_count < ACTIVE_LIMIT as usize {
                    break;
                }
                page += 1;
                continue;
            }

            if items_count < ACTIVE_LIMIT as usize {
                break;
            }

            page += 1;
        }

        let mut seen = HashSet::new();
        parsed.retain(|m| seen.insert(m.slug.clone()));

        Ok(parsed)
    }

    fn fetch_markets_from_active_slugs(&self, scope: MarketFetchScope) -> Result<Vec<Market>> {
        let slugs_url = format!(
            "{}/markets/active/slugs",
            self.base_url.trim_end_matches('/')
        );
        let slugs_response = self.client.get(slugs_url).send().with_context(|| {
            format!(
                "failed to fetch /markets/active/slugs from API within {}s timeout",
                self.timeout.as_secs()
            )
        })?;

        let slugs_status = slugs_response.status();
        if !slugs_status.is_success() {
            let body = slugs_response.text().unwrap_or_default();
            return Err(anyhow!(
                "HTTP {} while requesting /markets/active/slugs: {}",
                slugs_status.as_u16(),
                body
            ));
        }

        let slugs_json = slugs_response
            .json::<Value>()
            .context("failed to parse /markets/active/slugs response JSON")?;
        let slugs = extract_slugs(&slugs_json);
        if slugs.is_empty() {
            return Err(anyhow!("no slugs found in /markets/active/slugs response"));
        }
        let slug_count = slugs.len();

        let mut markets: Vec<Market> = Vec::new();
        let mut failures = 0usize;

        for slug in slugs {
            let url = format!("{}/markets/{}", self.base_url.trim_end_matches('/'), slug);
            let response = match self.client.get(url).send() {
                Ok(resp) => resp,
                Err(_) => {
                    failures += 1;
                    continue;
                }
            };

            if !response.status().is_success() {
                failures += 1;
                continue;
            }

            let value = match response.json::<Value>() {
                Ok(v) => v,
                Err(_) => {
                    failures += 1;
                    continue;
                }
            };

            if let Some(market) = parse_market(&value) {
                if scope.feed_only() && !market.resolution_source.requires_feed() {
                    continue;
                }
                markets.push(market);
            }
        }

        let mut seen = HashSet::new();
        markets.retain(|m| seen.insert(m.slug.clone()));

        if markets.is_empty() {
            return Err(anyhow!(
                "failed to resolve any markets from active slugs (slug_count={}, failed={})",
                slug_count,
                failures
            ));
        }

        Ok(markets)
    }

    fn try_read_disk_cache_entry(&self, key: &str) -> Option<Vec<Market>> {
        let path = self.cache_path.as_ref()?;
        let cache = read_disk_cache(path).ok()?;
        let entry = cache.entries.get(key)?;
        if is_expired(entry.fetched_at_ms, self.cache_ttl) {
            return None;
        }
        Some(entry.markets.clone())
    }

    fn write_disk_cache_entry(&self, key: &str, markets: &[Market]) {
        let Some(path) = &self.cache_path else {
            return;
        };

        let mut cache = read_disk_cache(path).unwrap_or_default();
        cache.entries.insert(
            key.to_string(),
            DiskCacheEntry {
                fetched_at_ms: now_epoch_ms(),
                markets: markets.to_vec(),
            },
        );

        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        if let Ok(serialized) = serde_json::to_string(&cache) {
            let _ = fs::write(path, serialized);
        }
    }
}

fn read_disk_cache(path: &Path) -> Result<DiskCache> {
    if !path.exists() {
        return Ok(DiskCache::default());
    }

    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read markets cache file {}", path.display()))?;
    let parsed = serde_json::from_str::<DiskCache>(&content)
        .with_context(|| format!("failed to parse markets cache file {}", path.display()))?;
    Ok(parsed)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_expired(fetched_at_ms: u64, ttl: Duration) -> bool {
    let age_ms = now_epoch_ms().saturating_sub(fetched_at_ms);
    age_ms > ttl.as_millis() as u64
}

fn extract_total_count(value: &Value) -> Option<usize> {
    let obj = value.as_object()?;
    for key in [
        "totalMarketsCount",
        "total_markets_count",
        "totalCount",
        "total_count",
    ] {
        if let Some(v) = obj.get(key) {
            if let Some(num) = parse_u32(v) {
                return Some(num as usize);
            }
        }
    }
    None
}

fn extract_market_items(value: &Value) -> Result<Vec<&Value>> {
    if let Some(array) = value.as_array() {
        return Ok(array.iter().collect());
    }

    if let Some(obj) = value.as_object() {
        if let Some(markets) = obj.get("markets").and_then(|v| v.as_array()) {
            return Ok(markets.iter().collect());
        }
        if let Some(data) = obj.get("data").and_then(|v| v.as_array()) {
            return Ok(data.iter().collect());
        }
    }

    Err(anyhow!(
        "unexpected markets API shape, expected array or object with markets/data"
    ))
}

fn extract_next_page(value: &Value) -> Option<u32> {
    let obj = value.as_object()?;
    for key in ["next_page", "nextPage"] {
        if let Some(v) = obj.get(key) {
            if let Some(num) = parse_u32(v) {
                if num > 0 {
                    return Some(num);
                }
            }
        }
    }
    None
}

fn parse_u32(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return u32::try_from(n).ok();
    }
    value.as_str().and_then(|s| s.parse::<u32>().ok())
}

fn extract_slugs(value: &Value) -> Vec<String> {
    let mut set = HashSet::new();
    collect_slugs(value, &mut set);
    let mut out = set.into_iter().collect::<Vec<_>>();
    out.sort();
    out
}

fn collect_slugs(value: &Value, out: &mut HashSet<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_slugs(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(slug) = map.get("slug").and_then(|v| v.as_str()) {
                if !slug.trim().is_empty() {
                    out.insert(slug.to_string());
                }
            }
            if let Some(markets) = map.get("markets") {
                collect_slugs(markets, out);
            }
            for nested in map.values() {
                collect_slugs(nested, out);
            }
        }
        _ => {}
    }
}

fn parse_market(value: &Value) -> Option<Market> {
    let obj = value.as_object()?;
    let price_oracle_metadata = obj
        .get("priceOracleMetadata")
        .or_else(|| obj.get("price_oracle_metadata"))
        .and_then(|v| v.as_object());
    let metadata = obj
        .get("metadata")
        .or_else(|| obj.get("marketMetadata"))
        .and_then(|v| v.as_object());

    let market_id = get_string(obj, &["id", "market_id", "marketId"]);
    let slug =
        get_string(obj, &["slug", "market_slug", "marketSlug"]).or_else(|| market_id.clone())?;
    let status = get_string(obj, &["status"]).unwrap_or_else(|| "active".to_string());
    let title = get_string(obj, &["title", "name", "question", "proxyTitle"]);
    let tags = get_string_array(obj, &["tags"]);

    let timeframe = get_string(
        obj,
        &[
            "timeframe",
            "interval",
            "duration",
            "market_timeframe",
            "marketTimeframe",
            "frequency",
        ],
    )
    .or_else(|| infer_timeframe(tags.as_deref(), title.as_deref(), slug.as_str()));
    let symbol = get_string(obj, &["oracle_symbol", "oracleSymbol", "symbol", "ticker"])
        .or_else(|| price_oracle_metadata.and_then(|meta| get_string(meta, &["symbol", "ticker"])));
    let asset = get_string(obj, &["asset", "base_asset", "baseAsset"]).or_else(|| {
        symbol
            .as_ref()
            .and_then(|s| s.split('/').next())
            .map(|s| s.to_ascii_uppercase())
    });

    let explicit_source = get_string(
        obj,
        &[
            "resolution_source",
            "resolutionSource",
            "oracle_source",
            "oracleSource",
            "source",
            "settlement_source",
            "settlementSource",
        ],
    );
    let automation_type = get_string(obj, &["automation_type", "automationType"]);
    let resolution_source = infer_resolution_source(
        explicit_source.as_deref(),
        automation_type.as_deref(),
        price_oracle_metadata,
    );

    let asset_class = get_string(obj, &["asset_class", "assetClass", "class", "category"])
        .or_else(|| {
            price_oracle_metadata
                .and_then(|meta| get_string(meta, &["assetType", "asset_type"]))
                .map(|asset_type| map_asset_type_to_class(&asset_type).to_string())
        })
        .unwrap_or_else(|| {
            infer_asset_class(asset.as_deref(), symbol.as_deref(), timeframe.as_deref()).to_string()
        });

    let question_price = metadata
        .and_then(|meta| get_string(meta, &["openPrice", "open_price", "questionPrice"]))
        .or_else(|| title.as_deref().and_then(parse_question_price_from_title));

    let deadline_keys: &[&str] = &[
        "deadline",
        "endDate",
        "end_date",
        "expiresAt",
        "expires_at",
        "closesAt",
        "closes_at",
        "resolutionDate",
        "resolution_date",
        "endTime",
        "end_time",
    ];
    let deadline = get_string(obj, deadline_keys)
        .or_else(|| metadata.and_then(|meta| get_string(meta, deadline_keys)))
        .or_else(|| {
            price_oracle_metadata.and_then(|meta| get_string(meta, deadline_keys))
        })
        .or_else(|| title.as_deref().and_then(parse_deadline_from_title));

    Some(Market {
        market_id,
        slug,
        status,
        asset_class: asset_class.to_ascii_lowercase(),
        asset,
        timeframe,
        question_price,
        deadline,
        resolution_source,
        symbol,
        title,
        raw: value.clone(),
    })
}

fn get_string(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = obj.get(*key) {
            if let Some(s) = value.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.trim().to_string());
                }
            } else if value.is_number() || value.is_boolean() {
                return Some(value.to_string());
            }
        }
    }

    None
}

fn get_string_array(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<Vec<String>> {
    for key in keys {
        let Some(value) = obj.get(*key) else {
            continue;
        };

        let Some(values) = value.as_array() else {
            continue;
        };

        let mut out = Vec::new();
        for item in values {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
                continue;
            }

            if let Some(map) = item.as_object() {
                if let Some(s) = map.get("name").and_then(|v| v.as_str()) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        out.push(trimmed.to_string());
                    }
                }
            }
        }

        if !out.is_empty() {
            return Some(out);
        }
    }

    None
}

fn infer_resolution_source(
    explicit_source: Option<&str>,
    automation_type: Option<&str>,
    price_oracle_metadata: Option<&serde_json::Map<String, Value>>,
) -> ResolutionSource {
    let explicit = ResolutionSource::from_str_lossy(explicit_source);
    if explicit != ResolutionSource::Unknown {
        return explicit;
    }

    if let Some(meta) = price_oracle_metadata {
        if get_string(meta, &["pythAddress", "pyth_address"]).is_some() {
            return ResolutionSource::Pyth;
        }
    }

    match automation_type
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "lumy" => ResolutionSource::Pyth,
        "manual" => ResolutionSource::Manual,
        "sports" => ResolutionSource::Internal,
        _ => ResolutionSource::Unknown,
    }
}

fn map_asset_type_to_class(asset_type: &str) -> &'static str {
    match asset_type.trim().to_ascii_uppercase().as_str() {
        "CRYPTO" => "crypto",
        "COMMODITIES" | "EQUITY" | "FX" | "RATES" => "financial",
        _ => "financial",
    }
}

fn infer_timeframe(tags: Option<&[String]>, title: Option<&str>, slug: &str) -> Option<String> {
    if let Some(tags) = tags {
        let mut generic: Option<String> = None;

        for tag in tags {
            let normalized = tag.trim().to_ascii_lowercase();
            if let Some(minutes) = normalized.strip_prefix("minutes ") {
                if let Ok(n) = minutes.trim().parse::<u32>() {
                    return Some(format!("{n}m"));
                }
            }
            if let Some(hours) = normalized.strip_prefix("hours ") {
                if let Ok(n) = hours.trim().parse::<u32>() {
                    return Some(format!("{n}h"));
                }
            }

            match normalized.as_str() {
                "minutely" => generic = Some("1m".to_string()),
                "hourly" => generic = Some("1h".to_string()),
                "daily" => generic = Some("1d".to_string()),
                "weekly" => generic = Some("1w".to_string()),
                _ => {}
            }
        }

        if generic.is_some() {
            return generic;
        }
    }

    let probe = format!("{} {}", title.unwrap_or(""), slug).to_ascii_lowercase();
    if probe.contains("minutely") {
        return Some("1m".to_string());
    }
    if probe.contains("hourly") {
        return Some("1h".to_string());
    }
    if probe.contains("daily") {
        return Some("1d".to_string());
    }
    if probe.contains("weekly") {
        return Some("1w".to_string());
    }

    None
}

fn parse_question_price_from_title(title: &str) -> Option<String> {
    let lowered = title.to_ascii_lowercase();
    for marker in [" above $", " below $", " above ", " below "] {
        let Some(idx) = lowered.find(marker) else {
            continue;
        };

        let mut out = String::new();
        let mut started = false;
        for ch in title[idx + marker.len()..].chars() {
            if ch.is_ascii_digit() || ch == '.' || ch == ',' {
                out.push(ch);
                started = true;
                continue;
            }
            if !started && (ch == '$' || ch.is_ascii_whitespace()) {
                continue;
            }
            break;
        }

        if out.is_empty() {
            continue;
        }

        let normalized = out.trim().trim_end_matches('.').replace(',', "");
        if !normalized.is_empty() && normalized.chars().any(|c| c.is_ascii_digit()) {
            return Some(normalized);
        }
    }

    None
}

fn parse_deadline_from_title(title: &str) -> Option<String> {
    let lowered = title.to_ascii_lowercase();
    for marker in [" on ", " by ", " before ", " at "] {
        let Some(idx) = lowered.find(marker) else {
            continue;
        };
        let rest = title[idx + marker.len()..].trim();
        let deadline = rest.trim_end_matches('?').trim();
        if !deadline.is_empty() {
            return Some(deadline.to_string());
        }
    }
    None
}

fn infer_asset_class(
    asset: Option<&str>,
    symbol: Option<&str>,
    timeframe: Option<&str>,
) -> &'static str {
    let mut probe = String::new();
    if let Some(asset) = asset {
        probe.push_str(asset);
        probe.push(' ');
    }
    if let Some(symbol) = symbol {
        probe.push_str(symbol);
        probe.push(' ');
    }
    if let Some(timeframe) = timeframe {
        probe.push_str(timeframe);
    }

    let probe = probe.to_ascii_uppercase();
    let financial_markers = [
        "EUR", "JPY", "GBP", "CHF", "AUD", "CAD", "USDJPY", "EURUSD", "SPX", "NDX", "DJI",
    ];

    if financial_markers.iter().any(|m| probe.contains(m)) {
        "financial"
    } else {
        "crypto"
    }
}

pub fn is_active_market_status(status: &str) -> bool {
    let value = status.to_ascii_lowercase();
    matches!(
        value.as_str(),
        "active" | "open" | "live" | "trading" | "running" | "enabled" | "funded"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn funded_status_is_active() {
        assert!(is_active_market_status("FUNDED"));
        assert!(is_active_market_status("funded"));
    }

    #[test]
    fn parse_market_supports_camel_case_and_lumy_source() {
        let value = json!({
            "id": 123,
            "slug": "btc-1h-test",
            "status": "FUNDED",
            "automationType": "lumy",
            "tags": ["Recurring", "Hourly"],
            "priceOracleMetadata": {
                "symbol": "BTC/USD",
                "assetType": "CRYPTO",
                "pythAddress": "0xfeed"
            }
        });

        let market = parse_market(&value).expect("market should parse");
        assert_eq!(market.slug, "btc-1h-test");
        assert_eq!(market.asset_class, "crypto");
        assert_eq!(market.timeframe.as_deref(), Some("1h"));
        assert_eq!(market.symbol.as_deref(), Some("BTC/USD"));
        assert_eq!(market.asset.as_deref(), Some("BTC"));
        assert_eq!(market.resolution_source, ResolutionSource::Pyth);
    }

    #[test]
    fn parse_market_supports_camel_case_resolution_source() {
        let value = json!({
            "id": 1,
            "slug": "eurusd-test",
            "status": "FUNDED",
            "resolutionSource": "CHAINLINK_DS",
            "assetClass": "financial"
        });

        let market = parse_market(&value).expect("market should parse");
        assert_eq!(market.resolution_source, ResolutionSource::ChainlinkDs);
        assert_eq!(market.asset_class, "financial");
    }

    #[test]
    fn parse_market_extracts_question_price_from_title() {
        let value = json!({
            "id": 7,
            "slug": "btc-threshold",
            "status": "FUNDED",
            "title": "$BTC above $68,587.34 on Feb 27, 10:00 UTC?",
            "automationType": "lumy",
            "tags": ["Hourly"]
        });

        let market = parse_market(&value).expect("market should parse");
        assert_eq!(market.question_price.as_deref(), Some("68587.34"));
        assert_eq!(market.timeframe.as_deref(), Some("1h"));
    }

    #[test]
    fn parse_market_prefers_metadata_open_price() {
        let value = json!({
            "id": 9,
            "slug": "eth-threshold",
            "status": "FUNDED",
            "title": "$ETH above $2,000.00 on Feb 27, 10:00 UTC?",
            "metadata": { "openPrice": "1999.12" }
        });

        let market = parse_market(&value).expect("market should parse");
        assert_eq!(market.question_price.as_deref(), Some("1999.12"));
    }

    #[test]
    fn infer_timeframe_from_subtype_tag() {
        let tags = vec!["Hourly".to_string(), "Minutes 5".to_string()];
        let timeframe = infer_timeframe(Some(&tags), None, "slug");
        assert_eq!(timeframe.as_deref(), Some("5m"));
    }
}
