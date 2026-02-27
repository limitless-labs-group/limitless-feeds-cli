use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use crate::models::{CatalogFile, FeedEntry, OverrideEntry, OverridesFile, Provider};

const EMBEDDED_FEEDS: &str = include_str!("../catalog/feeds.json");
const EMBEDDED_OVERRIDES: &str = include_str!("../catalog/overrides.json");

#[derive(Debug, Clone)]
pub struct Catalog {
    feeds: Vec<FeedEntry>,
    overrides: HashMap<String, OverrideEntry>,
    by_provider_feed: HashMap<(Provider, String), FeedEntry>,
    hash: String,
}

impl Catalog {
    pub fn load_embedded() -> Result<Self> {
        let parsed = serde_json::from_str::<CatalogFile>(EMBEDDED_FEEDS)
            .context("failed to parse embedded catalog/feeds.json")?;

        let overrides = serde_json::from_str::<OverridesFile>(EMBEDDED_OVERRIDES)
            .context("failed to parse embedded catalog/overrides.json")?;

        let mut by_provider_feed = HashMap::new();
        for feed in &parsed.feeds {
            by_provider_feed.insert((feed.provider.clone(), feed.feed_id.clone()), feed.clone());
        }

        let mut overrides_map = HashMap::new();
        for entry in overrides.overrides {
            overrides_map.insert(entry.slug.clone(), entry);
        }

        let hash = {
            let mut hasher = Sha256::new();
            hasher.update(EMBEDDED_FEEDS.as_bytes());
            format!("{:x}", hasher.finalize())
        };

        Ok(Self {
            feeds: parsed.feeds,
            overrides: overrides_map,
            by_provider_feed,
            hash,
        })
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn feeds(&self) -> &[FeedEntry] {
        &self.feeds
    }

    pub fn find_feed(&self, provider: &Provider, feed_id: &str) -> Option<&FeedEntry> {
        self.by_provider_feed
            .get(&(provider.clone(), feed_id.to_string()))
    }

    pub fn override_for_slug(&self, slug: &str) -> Option<&OverrideEntry> {
        self.overrides.get(slug)
    }
}

pub fn normalize_symbol(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase()
}
