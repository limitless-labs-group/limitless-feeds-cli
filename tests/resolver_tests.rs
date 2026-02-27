use limitless_feeds_cli::catalog::Catalog;
use limitless_feeds_cli::models::{Market, MatchConfidence, ResolutionSource};
use limitless_feeds_cli::resolver::{compute_check_outcome, resolve_market, resolve_markets};

fn market(
    slug: &str,
    source: ResolutionSource,
    asset: Option<&str>,
    symbol: Option<&str>,
) -> Market {
    Market {
        market_id: None,
        slug: slug.to_string(),
        status: "active".to_string(),
        asset_class: "crypto".to_string(),
        asset: asset.map(|s| s.to_string()),
        timeframe: Some("1h".to_string()),
        question_price: None,
        deadline: None,
        resolution_source: source,
        symbol: symbol.map(|s| s.to_string()),
        title: None,
        raw: serde_json::json!({}),
    }
}

#[test]
fn resolves_binance_by_symbol() {
    let catalog = Catalog::load_embedded().expect("catalog should load");
    let m = market(
        "btc-1h",
        ResolutionSource::Binance,
        Some("BTC"),
        Some("BTC/USD"),
    );

    let resolution = resolve_market(&catalog, &m);

    assert_eq!(resolution.confidence, MatchConfidence::SymbolMatch);
    let feed = resolution.feed.expect("expected resolved feed");
    assert_eq!(feed.provider.to_string(), "binance");
    assert_eq!(feed.feed_id, "BTCUSDT");
}

#[test]
fn unresolved_when_required_feed_missing() {
    let catalog = Catalog::load_embedded().expect("catalog should load");
    let m = market(
        "zzz-1h",
        ResolutionSource::Pyth,
        Some("ZZZ"),
        Some("ZZZ/USD"),
    );

    let resolution = resolve_market(&catalog, &m);

    assert_eq!(resolution.confidence, MatchConfidence::Unresolved);
    assert!(resolution.feed.is_none());
}

#[test]
fn resolve_check_exit_codes_follow_spec() {
    let catalog = Catalog::load_embedded().expect("catalog should load");
    let markets = vec![
        market(
            "btc-symbol",
            ResolutionSource::Pyth,
            Some("BTC"),
            Some("BTC/USD"),
        ),
        Market {
            market_id: None,
            slug: "btc-heuristic".to_string(),
            status: "active".to_string(),
            asset_class: "crypto".to_string(),
            asset: None,
            timeframe: Some("1h".to_string()),
            question_price: None,
            deadline: None,
            resolution_source: ResolutionSource::Pyth,
            symbol: None,
            title: Some("Will BTC close above 100k".to_string()),
            raw: serde_json::json!({}),
        },
    ];

    let resolutions = resolve_markets(&catalog, &markets);
    let outcome = compute_check_outcome(&resolutions);
    assert_eq!(outcome.exit_code, 2);

    let unresolved_markets = vec![market(
        "unknown-market",
        ResolutionSource::ChainlinkDs,
        Some("UNKNOWN"),
        Some("UNKNOWN/USD"),
    )];
    let unresolved = resolve_markets(&catalog, &unresolved_markets);
    let unresolved_outcome = compute_check_outcome(&unresolved);
    assert_eq!(unresolved_outcome.exit_code, 3);
}
