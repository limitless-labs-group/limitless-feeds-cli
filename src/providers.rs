use anyhow::{anyhow, Context, Result};
use chrono::{TimeZone, Utc};
use reqwest::blocking::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::models::{ChainlinkSecrets, PriceUpdate, ResolvedFeed};

pub struct ProviderClient {
    client: Client,
}

impl ProviderClient {
    pub fn new(timeout: Duration) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .timeout(timeout)
            .build()
            .context("failed to build provider HTTP client")?;

        Ok(Self { client })
    }

    pub fn fetch_update(
        &self,
        feed: &ResolvedFeed,
        chainlink_secrets: Option<&ChainlinkSecrets>,
    ) -> Result<PriceUpdate> {
        match feed.provider {
            crate::models::Provider::Binance => self.fetch_binance(feed),
            crate::models::Provider::Pyth => self.fetch_pyth(feed),
            crate::models::Provider::ChainlinkDs => {
                self.fetch_chainlink_ds(feed, chainlink_secrets)
            }
        }
    }

    fn fetch_binance(&self, feed: &ResolvedFeed) -> Result<PriceUpdate> {
        let symbol = to_binance_symbol(&feed.symbol);

        let value = self
            .client
            .get("https://api.binance.com/api/v3/ticker/price")
            .query(&[("symbol", symbol.as_str())])
            .send()
            .context("failed to request binance ticker")?
            .error_for_status()
            .context("binance ticker returned non-success status")?
            .json::<Value>()
            .context("failed to parse binance ticker response")?;

        let price = value
            .get("price")
            .and_then(|v| v.as_str())
            .and_then(|v| v.parse::<f64>().ok());

        Ok(PriceUpdate {
            provider: feed.provider.clone(),
            feed_id: feed.feed_id.clone(),
            symbol: feed.symbol.clone(),
            observed_at: Utc::now(),
            price,
            sequence: None,
            raw: value,
        })
    }

    fn fetch_pyth(&self, feed: &ResolvedFeed) -> Result<PriceUpdate> {
        let value = self
            .client
            .get("https://hermes.pyth.network/v2/updates/price/latest")
            .query(&[("ids[]", feed.feed_id.as_str()), ("parsed", "true")])
            .send()
            .context("failed to request pyth latest price")?
            .error_for_status()
            .context("pyth latest price returned non-success status")?
            .json::<Value>()
            .context("failed to parse pyth latest price response")?;

        let parsed = value
            .get("parsed")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .ok_or_else(|| anyhow!("pyth response missing parsed[0]"))?;

        let publish_time_secs = parsed
            .get("price")
            .and_then(|p| p.get("publish_time"))
            .and_then(|v| v.as_i64())
            .or_else(|| parsed.get("publish_time").and_then(|v| v.as_i64()));

        let observed_at = publish_time_secs
            .and_then(|secs| Utc.timestamp_opt(secs, 0).single())
            .unwrap_or_else(Utc::now);

        let price_raw = parsed
            .get("price")
            .and_then(|p| p.get("price"))
            .and_then(|v| v.as_str())
            .and_then(|v| v.parse::<f64>().ok());

        let expo = parsed
            .get("price")
            .and_then(|p| p.get("expo"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        let adjusted_price = price_raw.map(|p| p * 10f64.powi(expo as i32));

        Ok(PriceUpdate {
            provider: feed.provider.clone(),
            feed_id: feed.feed_id.clone(),
            symbol: feed.symbol.clone(),
            observed_at,
            price: adjusted_price,
            sequence: None,
            raw: value,
        })
    }

    fn fetch_chainlink_ds(
        &self,
        feed: &ResolvedFeed,
        chainlink_secrets: Option<&ChainlinkSecrets>,
    ) -> Result<PriceUpdate> {
        let Some(secrets) = chainlink_secrets else {
            return Err(anyhow!(
                "chainlink_ds probe requires CHAINLINK_DS_CLIENT_ID, CHAINLINK_DS_CLIENT_SECRET, CHAINLINK_DS_API_KEY"
            ));
        };

        let api_url = std::env::var("CHAINLINK_DS_API_URL")
            .unwrap_or_else(|_| "https://api.dataengine.chain.link".to_string());
        let path_with_query = format!("/api/v1/reports/latest?feedID={}", feed.feed_id);

        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default();

        let body_hash = sha256_hex(&[]);
        let string_to_sign = format!(
            "GET {} {} {} {}",
            path_with_query, body_hash, secrets.api_key, timestamp_ms
        );
        let signature =
            hmac_sha256_hex(secrets.client_secret.as_bytes(), string_to_sign.as_bytes());

        let url = format!("{}{}", api_url.trim_end_matches('/'), path_with_query);
        let response = self
            .client
            .get(url)
            .header("Authorization", secrets.api_key.clone())
            .header("X-Authorization-Timestamp", timestamp_ms.to_string())
            .header("X-Authorization-Signature-SHA256", signature)
            .send()
            .context("failed to request chainlink data streams report")?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(anyhow!(
                "chainlink_ds returned HTTP {}: {}",
                status.as_u16(),
                body
            ));
        }

        let value = response
            .json::<Value>()
            .context("failed to parse chainlink_ds response JSON")?;

        let observed_at = extract_observation_timestamp(&value)
            .and_then(timestamp_to_datetime)
            .unwrap_or_else(Utc::now);

        let price = extract_first_f64(
            &value,
            &[
                "price",
                "benchmarkPrice",
                "midPrice",
                "value",
                "answer",
                "median",
            ],
        );

        Ok(PriceUpdate {
            provider: feed.provider.clone(),
            feed_id: feed.feed_id.clone(),
            symbol: feed.symbol.clone(),
            observed_at,
            price,
            sequence: None,
            raw: value,
        })
    }
}

fn to_binance_symbol(symbol: &str) -> String {
    let compact = symbol
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();

    if compact.ends_with("USD") {
        return compact.replacen("USD", "USDT", 1);
    }

    compact
}

fn extract_observation_timestamp(value: &Value) -> Option<i64> {
    extract_first_i64(
        value,
        &[
            "observationsTimestamp",
            "observationTimestamp",
            "timestamp",
            "validFromTimestamp",
        ],
    )
}

fn timestamp_to_datetime(timestamp: i64) -> Option<chrono::DateTime<Utc>> {
    if timestamp > 1_000_000_000_000 {
        let secs = timestamp / 1000;
        let nanos = ((timestamp % 1000) * 1_000_000) as u32;
        Utc.timestamp_opt(secs, nanos).single()
    } else {
        Utc.timestamp_opt(timestamp, 0).single()
    }
}

fn extract_first_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(v) = map.get(*key) {
                    if let Some(n) = v
                        .as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    {
                        return Some(n);
                    }
                }
            }
            for nested in map.values() {
                if let Some(found) = extract_first_i64(nested, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for nested in items {
                if let Some(found) = extract_first_i64(nested, keys) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_first_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(v) = map.get(*key) {
                    if let Some(n) = v
                        .as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    {
                        return Some(n);
                    }
                }
            }
            for nested in map.values() {
                if let Some(found) = extract_first_f64(nested, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for nested in items {
                if let Some(found) = extract_first_f64(nested, keys) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut normalized_key = if key.len() > BLOCK_SIZE {
        let mut hasher = Sha256::new();
        hasher.update(key);
        hasher.finalize().to_vec()
    } else {
        key.to_vec()
    };
    normalized_key.resize(BLOCK_SIZE, 0);

    let mut o_key_pad = vec![0u8; BLOCK_SIZE];
    let mut i_key_pad = vec![0u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        o_key_pad[i] = normalized_key[i] ^ 0x5c;
        i_key_pad[i] = normalized_key[i] ^ 0x36;
    }

    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_digest);
    hex_lower(&outer.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}
