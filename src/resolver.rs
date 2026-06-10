use std::collections::{BTreeSet, HashSet};

use crate::catalog::{normalize_symbol, Catalog};
use crate::constants::{EXIT_FAIL, EXIT_OK, EXIT_WARN};
use crate::models::{
    FeedEntry, Market, MarketResolution, MatchConfidence, Provider, ResolutionSource, ResolvedFeed,
};

#[derive(Debug, Clone)]
pub struct ResolveCheckOutcome {
    pub exit_code: i32,
    pub unresolved_slugs: Vec<String>,
    pub heuristic_slugs: Vec<String>,
    pub invalid_catalog_references: Vec<String>,
}

pub fn resolve_market(catalog: &Catalog, market: &Market) -> MarketResolution {
    if let Some(override_entry) = catalog.override_for_slug(&market.slug) {
        if let Some(feed) = catalog.find_feed(&override_entry.provider, &override_entry.feed_id) {
            return resolution_with_feed(
                market,
                feed,
                MatchConfidence::ExactOverride,
                override_entry.reason.clone(),
            );
        }

        return unresolved(
            market,
            format!(
                "override points to missing catalog feed {}:{}",
                override_entry.provider, override_entry.feed_id
            ),
        );
    }

    // The Limitless API now returns authoritative oracle wiring inline on each
    // market (`priceOracleMetadata`: chartSource + pyth/chainlink feed id).
    // Prefer it over static-catalog symbol matching: it is exact, never stales,
    // and corrects provider mismatches the hand catalog can carry. Falls back to
    // the catalog when the metadata is absent or lacks a usable feed id.
    if let Some(feed) = oracle_metadata_feed(market) {
        return resolution_with_feed(
            market,
            &feed,
            MatchConfidence::OracleMetadata,
            Some("resolved from market priceOracleMetadata (authoritative)".to_string()),
        );
    }

    let preferred_provider = market.resolution_source.preferred_provider();
    if let Some(feed) = symbol_match(catalog, market, preferred_provider.as_ref()) {
        return resolution_with_feed(market, feed, MatchConfidence::SymbolMatch, None);
    }

    if let Some(feed) = heuristic_match(catalog, market, preferred_provider.as_ref()) {
        return resolution_with_feed(
            market,
            feed,
            MatchConfidence::HeuristicMatch,
            Some("matched by slug/title ticker heuristic".to_string()),
        );
    }

    if market.resolution_source.requires_feed() {
        return unresolved(
            market,
            format!(
                "no catalog match for market symbol/asset under source {}",
                market.resolution_source
            ),
        );
    }

    unresolved(
        market,
        "resolution source does not require external feed".to_string(),
    )
}

pub fn resolve_markets(catalog: &Catalog, markets: &[Market]) -> Vec<MarketResolution> {
    let mut out: Vec<MarketResolution> =
        markets.iter().map(|m| resolve_market(catalog, m)).collect();
    sort_resolutions(&mut out);
    out
}

pub fn sort_resolutions(resolutions: &mut [MarketResolution]) {
    resolutions.sort_by(|a, b| {
        a.asset_class
            .cmp(&b.asset_class)
            .then_with(|| a.asset.cmp(&b.asset))
            .then_with(|| a.timeframe.cmp(&b.timeframe))
            .then_with(|| a.market_slug.cmp(&b.market_slug))
    });
}

pub fn compute_check_outcome(resolutions: &[MarketResolution]) -> ResolveCheckOutcome {
    let unresolved_slugs: Vec<String> = resolutions
        .iter()
        .filter(|r| r.needs_attention())
        .map(|r| r.market_slug.clone())
        .collect();

    let heuristic_slugs: Vec<String> = resolutions
        .iter()
        .filter(|r| r.confidence == MatchConfidence::HeuristicMatch)
        .map(|r| r.market_slug.clone())
        .collect();

    let invalid_catalog_references: Vec<String> = resolutions
        .iter()
        .filter(|r| r.resolution_source.requires_feed() && r.feed.is_none())
        .map(|r| r.market_slug.clone())
        .collect();

    let exit_code = if !unresolved_slugs.is_empty() || !invalid_catalog_references.is_empty() {
        EXIT_FAIL
    } else if !heuristic_slugs.is_empty() {
        EXIT_WARN
    } else {
        EXIT_OK
    };

    ResolveCheckOutcome {
        exit_code,
        unresolved_slugs,
        heuristic_slugs,
        invalid_catalog_references,
    }
}

pub fn suggested_override_snippet(market: &Market) -> String {
    let provider = market
        .resolution_source
        .preferred_provider()
        .unwrap_or(Provider::Pyth)
        .as_str()
        .to_string();

    format!(
        "{{\"slug\":\"{}\",\"provider\":\"{}\",\"feed_id\":\"<feed-id>\"}}",
        market.slug, provider
    )
}

/// Build a feed straight from the market's inline `priceOracleMetadata`.
/// Returns `None` (so resolution falls back to the catalog) when the metadata
/// is missing or its provider has no usable feed id in the payload.
fn oracle_metadata_feed(market: &Market) -> Option<FeedEntry> {
    let md = market.raw.get("priceOracleMetadata")?;
    if md.is_null() {
        return None;
    }

    let str_field = |key: &str| {
        md.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let provider = Provider::from_str_lossy(&str_field("chartSource")?)?;
    let feed_id = match provider {
        Provider::Pyth => str_field("pythAddress"),
        Provider::ChainlinkDs => {
            str_field("chainlinkFeedId").or_else(|| str_field("chainlinkFeedAddress"))
        }
        // The metadata carries no binance symbol; defer to the catalog.
        Provider::Binance => None,
    }?;

    let symbol = str_field("symbol")
        .or_else(|| str_field("ticker"))
        .or_else(|| market.asset.clone())
        .unwrap_or_else(|| market.slug.clone());

    Some(FeedEntry {
        provider,
        feed_id,
        symbol,
        decimals: 0,
        expected_update_ms: None,
        notes: Some("from market priceOracleMetadata".to_string()),
        aliases: Vec::new(),
        binance_symbol: None,
    })
}

fn resolution_with_feed(
    market: &Market,
    feed: &FeedEntry,
    confidence: MatchConfidence,
    reason: Option<String>,
) -> MarketResolution {
    MarketResolution {
        market_slug: market.slug.clone(),
        market_id: market.market_id.clone(),
        title: market.title.clone(),
        status: market.status.clone(),
        asset_class: market.asset_class.clone(),
        asset: market.asset.clone(),
        timeframe: market.timeframe.clone(),
        question_price: market.question_price.clone(),
        deadline: market.deadline.clone(),
        resolution_source: market.resolution_source.clone(),
        feed: Some(ResolvedFeed {
            provider: feed.provider.clone(),
            feed_id: feed.feed_id.clone(),
            symbol: feed.symbol.clone(),
            decimals: feed.decimals,
            expected_update_ms: feed.expected_update_ms,
        }),
        confidence,
        reason,
    }
}

fn unresolved(market: &Market, reason: String) -> MarketResolution {
    MarketResolution {
        market_slug: market.slug.clone(),
        market_id: market.market_id.clone(),
        title: market.title.clone(),
        status: market.status.clone(),
        asset_class: market.asset_class.clone(),
        asset: market.asset.clone(),
        timeframe: market.timeframe.clone(),
        question_price: market.question_price.clone(),
        deadline: market.deadline.clone(),
        resolution_source: market.resolution_source.clone(),
        feed: None,
        confidence: MatchConfidence::Unresolved,
        reason: Some(reason),
    }
}

fn symbol_match<'a>(
    catalog: &'a Catalog,
    market: &Market,
    preferred_provider: Option<&Provider>,
) -> Option<&'a FeedEntry> {
    let candidates = candidate_symbols(market);
    if candidates.is_empty() {
        return None;
    }

    let mut scored: Vec<(&FeedEntry, usize)> = catalog
        .feeds()
        .iter()
        .filter(|feed| preferred_provider.map_or(true, |provider| provider == &feed.provider))
        .filter_map(|feed| {
            let feed_norm = normalize_symbol(&feed.symbol);
            let alias_norms: HashSet<String> =
                feed.aliases.iter().map(|a| normalize_symbol(a)).collect();
            let binance_norm = feed.binance_symbol.as_ref().map(|b| normalize_symbol(b));

            let mut best_score: Option<usize> = None;
            for candidate in &candidates {
                let mut score = 0usize;
                if candidate == &feed_norm {
                    score = score.max(4);
                }
                if alias_norms.contains(candidate) {
                    score = score.max(3);
                }
                if binance_norm.as_ref() == Some(candidate) {
                    score = score.max(3);
                }

                if score > 0 {
                    best_score = Some(best_score.map_or(score, |prev| prev.max(score)));
                }
            }

            best_score.map(|score| (feed, score))
        })
        .collect();

    scored.sort_by(|(a_feed, a_score), (b_feed, b_score)| {
        b_score
            .cmp(a_score)
            .then_with(|| a_feed.symbol.cmp(&b_feed.symbol))
            .then_with(|| a_feed.feed_id.cmp(&b_feed.feed_id))
    });

    scored.first().map(|(feed, _)| *feed)
}

fn heuristic_match<'a>(
    catalog: &'a Catalog,
    market: &Market,
    preferred_provider: Option<&Provider>,
) -> Option<&'a FeedEntry> {
    let tokens = slug_and_title_tokens(market);
    if tokens.is_empty() {
        return None;
    }

    let mut candidates: Vec<&FeedEntry> = catalog
        .feeds()
        .iter()
        .filter(|feed| preferred_provider.map_or(true, |provider| provider == &feed.provider))
        .filter(|feed| {
            let base = feed
                .symbol
                .split('/')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            tokens.contains(&base)
        })
        .collect();

    candidates.sort_by(|a, b| {
        a.symbol
            .cmp(&b.symbol)
            .then_with(|| a.feed_id.cmp(&b.feed_id))
    });
    candidates.first().copied()
}

fn candidate_symbols(market: &Market) -> BTreeSet<String> {
    let mut out = BTreeSet::new();

    if let Some(asset) = &market.asset {
        let asset = asset.trim().to_ascii_uppercase();
        if !asset.is_empty() {
            out.insert(normalize_symbol(&asset));
            out.insert(normalize_symbol(&format!("{asset}/USD")));
            out.insert(normalize_symbol(&format!("{asset}/USDT")));
        }
    }

    if let Some(symbol) = &market.symbol {
        let symbol = symbol.trim().to_ascii_uppercase();
        if !symbol.is_empty() {
            out.insert(normalize_symbol(&symbol));
        }
    }

    if let Some(oracle_symbol) = market
        .raw
        .get("oracle_symbol")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    {
        out.insert(normalize_symbol(&oracle_symbol));
    }

    out
}

fn slug_and_title_tokens(market: &Market) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();

    for value in [&market.slug, market.title.as_deref().unwrap_or_default()] {
        for token in value
            .split(|c: char| !c.is_ascii_alphanumeric())
            .map(|t| t.to_ascii_uppercase())
        {
            if token.len() >= 3 && token.len() <= 8 {
                tokens.insert(token);
            }
        }
    }

    tokens
}

pub fn is_feed_based_source(source: &ResolutionSource) -> bool {
    source.requires_feed()
}
