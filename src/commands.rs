use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::time::Duration;

use crate::catalog::Catalog;
use crate::cli::{
    AssetClassFilter, Cli, Commands, FeedsCommand, FeedsListArgs, HealthCommand, HealthSmokeArgs,
    MarketsCommand, MarketsListArgs, MarketsOnlyFilter, ProviderArg, SourceFilter,
};
use crate::client::{is_active_market_status, MarketsApiClient};
use crate::config::{
    load_file_config, save_file_config, ChainlinkDsConfig, FileConfig, RuntimeConfig,
};
use crate::constants::{DEFAULT_CACHE_TTL_SECS, DEFAULT_MARKETS_CACHE_FILE_NAME, EXIT_OK};
use crate::health::{aggregate_health_exit_code, smoke_feed, smoke_many};
use crate::listen::{run_listen, run_replay};
use crate::models::{
    FeedEntry, HealthReport, Market, MarketResolution, MatchConfidence, Provider, ResolvedFeed,
};
use crate::output::{print_detail, print_json, print_table, truncate, OutputFormat};
use crate::resolver::{
    is_feed_based_source, resolve_market, resolve_markets,
    suggested_override_snippet,
};

pub fn execute(cli: Cli) -> Result<i32> {
    let runtime = crate::config::build_runtime_config(&cli)?;
    if matches!(cli.command, Commands::Setup) {
        return execute_setup(&runtime);
    }
    let catalog = Catalog::load_embedded()?;

    if cli.verbose {
        eprintln!(
            "Using config {} | api {} | timeout {}s | api_key={} | catalog_hash {}",
            runtime.config_path.display(),
            runtime.api_url,
            runtime.timeout,
            if runtime.api_key.is_some() {
                "set"
            } else {
                "unset"
            },
            catalog.hash()
        );
    }

    let build_markets_client = || {
        MarketsApiClient::new(
            runtime.api_url.clone(),
            Duration::from_secs(runtime.timeout),
            Duration::from_secs(DEFAULT_CACHE_TTL_SECS),
            runtime.api_key.as_deref(),
            Some(
                runtime
                    .config_path
                    .with_file_name(DEFAULT_MARKETS_CACHE_FILE_NAME),
            ),
        )
    };

    match cli.command {
        Commands::Markets { command } => {
            let mut markets_client = build_markets_client()?;
            execute_markets(
                command,
                &cli.output,
                &runtime,
                &catalog,
                &mut markets_client,
            )
        }
        Commands::Feeds { command } => execute_feeds(command, &cli.output, &catalog),
        Commands::Health { command } => {
            let mut markets_client = build_markets_client()?;
            execute_health(
                command,
                &cli.output,
                &runtime,
                &catalog,
                &mut markets_client,
            )
        }
        Commands::Listen(args) => {
            let mut markets_client = build_markets_client()?;
            execute_listen(
                args.market,
                args.duration,
                args.format,
                args.stdout,
                args.out,
                &runtime,
                &catalog,
                &mut markets_client,
            )
        }
        Commands::Replay(args) => {
            run_replay(&args.input, args.speed)?;
            Ok(EXIT_OK)
        }
        Commands::Setup => unreachable!("setup handled before catalog/client boot"),
    }
}

fn execute_markets(
    command: MarketsCommand,
    output: &OutputFormat,
    _runtime: &RuntimeConfig,
    catalog: &Catalog,
    markets_client: &mut MarketsApiClient,
) -> Result<i32> {
    match command {
        MarketsCommand::List(args) => {
            let markets = if args.all_markets {
                active_markets(markets_client.fetch_markets()?)
            } else {
                active_markets(markets_client.fetch_feed_markets()?)
            };
            let mut resolutions = resolve_markets(catalog, &markets);

            if !args.all_markets {
                resolutions.retain(|r| is_feed_based_source(&r.resolution_source));
            }

            filter_resolutions(&mut resolutions, &args);

            match output {
                OutputFormat::Json => print_json(&resolutions)?,
                OutputFormat::Table => print_markets_list_table(&resolutions),
            }

            Ok(EXIT_OK)
        }
        MarketsCommand::Get { slug } => {
            let market = markets_client.fetch_market_by_slug(&slug)?;

            let resolution = resolve_market(catalog, &market);
            if matches!(output, OutputFormat::Json) {
                #[derive(Serialize)]
                struct Payload<'a> {
                    market: &'a Market,
                    resolution: &'a MarketResolution,
                    explanation: String,
                    suggested_override: Option<String>,
                }

                let payload = Payload {
                    market: &market,
                    resolution: &resolution,
                    explanation: explain_resolution(&resolution),
                    suggested_override: if resolution.needs_attention() {
                        Some(suggested_override_snippet(&market))
                    } else {
                        None
                    },
                };

                print_json(&payload)?;
            } else {
                let mut rows = vec![
                    ("Slug", market.slug.clone()),
                    (
                        "Title",
                        market.title.clone().unwrap_or_else(|| "-".to_string()),
                    ),
                    ("Status", market.status.clone()),
                    ("Asset Class", market.asset_class.clone()),
                    (
                        "Asset",
                        market.asset.clone().unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        "Timeframe",
                        market.timeframe.clone().unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        "Question Price",
                        market
                            .question_price
                            .clone()
                            .unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        "Deadline",
                        market
                            .deadline
                            .clone()
                            .unwrap_or_else(|| "-".to_string()),
                    ),
                    ("Resolution Source", market.resolution_source.to_string()),
                    ("Mapping Confidence", resolution.confidence.to_string()),
                    (
                        "Provider",
                        resolution
                            .feed
                            .as_ref()
                            .map(|f| f.provider.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        "Feed ID",
                        resolution
                            .feed
                            .as_ref()
                            .map(|f| f.feed_id.clone())
                            .unwrap_or_else(|| "-".to_string()),
                    ),
                    ("Explanation", explain_resolution(&resolution)),
                ];

                if resolution.needs_attention() {
                    rows.push(("Suggested Override", suggested_override_snippet(&market)));
                }

                print_detail(rows);
            }

            Ok(EXIT_OK)
        }
        MarketsCommand::Export { out } => {
            let markets = active_markets(markets_client.fetch_markets()?);
            let resolutions = resolve_markets(catalog, &markets);

            #[derive(Serialize)]
            struct ExportDocument<'a> {
                generated_at: chrono::DateTime<chrono::Utc>,
                cli_version: &'a str,
                catalog_hash: &'a str,
                markets: Vec<MarketResolution>,
            }

            let doc = ExportDocument {
                generated_at: Utc::now(),
                cli_version: crate::VERSION,
                catalog_hash: catalog.hash(),
                markets: resolutions,
            };

            fs::write(&out, serde_json::to_string_pretty(&doc)?)
                .with_context(|| format!("failed to write export file {out}"))?;
            println!("Wrote {}", out);
            Ok(EXIT_OK)
        }
    }
}

fn execute_feeds(command: FeedsCommand, output: &OutputFormat, catalog: &Catalog) -> Result<i32> {
    match command {
        FeedsCommand::List(args) => {
            let mut feeds: Vec<FeedEntry> = catalog.feeds().to_vec();
            feeds.retain(|feed| feed_matches(feed, &args));
            feeds.sort_by(|a, b| {
                a.provider
                    .as_str()
                    .cmp(b.provider.as_str())
                    .then_with(|| a.symbol.cmp(&b.symbol))
                    .then_with(|| a.feed_id.cmp(&b.feed_id))
            });

            match output {
                OutputFormat::Json => print_json(&feeds)?,
                OutputFormat::Table => {
                    let headers = [
                        "Provider",
                        "Symbol",
                        "Feed ID",
                        "Decimals",
                        "Expected Update (ms)",
                    ];
                    let rows = feeds
                        .iter()
                        .map(|f| {
                            vec![
                                f.provider.to_string(),
                                f.symbol.clone(),
                                f.feed_id.clone(),
                                f.decimals.to_string(),
                                f.expected_update_ms
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".to_string()),
                            ]
                        })
                        .collect::<Vec<_>>();
                    print_table(&headers, &rows);
                }
            }

            Ok(EXIT_OK)
        }
        FeedsCommand::Get { feed } => {
            let (provider, feed_id) = parse_provider_feed_key(&feed)?;
            let entry = catalog
                .find_feed(&provider, &feed_id)
                .ok_or_else(|| anyhow!("feed not found: {feed}"))?;

            match output {
                OutputFormat::Json => print_json(entry)?,
                OutputFormat::Table => {
                    let rows = vec![
                        ("Provider", entry.provider.to_string()),
                        ("Symbol", entry.symbol.clone()),
                        ("Feed ID", entry.feed_id.clone()),
                        ("Decimals", entry.decimals.to_string()),
                        (
                            "Expected Update (ms)",
                            entry
                                .expected_update_ms
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "-".to_string()),
                        ),
                        (
                            "Notes",
                            entry.notes.clone().unwrap_or_else(|| "-".to_string()),
                        ),
                    ];
                    print_detail(rows);
                }
            }

            Ok(EXIT_OK)
        }
    }
}

fn execute_health(
    command: HealthCommand,
    output: &OutputFormat,
    runtime: &RuntimeConfig,
    catalog: &Catalog,
    markets_client: &mut MarketsApiClient,
) -> Result<i32> {
    match command {
        HealthCommand::Smoke(args) => {
            let targets = collect_health_targets(&args, catalog, markets_client)?;
            if targets.is_empty() {
                return Err(anyhow!(
                    "no health smoke targets found (check --market, --provider/--feed-id, or --active filters)"
                ));
            }

            let timeout = Duration::from_secs(args.per_feed_timeout.unwrap_or(runtime.timeout));
            let duration = Duration::from_secs(args.duration);
            let reports = if targets.len() == 1 {
                vec![smoke_feed(
                    &targets[0],
                    duration,
                    timeout,
                    runtime.chainlink_secrets.as_ref(),
                )]
            } else {
                smoke_many(
                    targets,
                    duration,
                    timeout,
                    args.concurrency,
                    runtime.chainlink_secrets.clone(),
                )
            };

            match output {
                OutputFormat::Json => print_json(&reports)?,
                OutputFormat::Table => print_health_reports_table(&reports),
            }

            Ok(aggregate_health_exit_code(&reports))
        }
    }
}

fn execute_listen(
    market_slug: String,
    duration_secs: Option<u64>,
    format: crate::cli::StreamFormat,
    stdout: bool,
    out: Option<String>,
    runtime: &RuntimeConfig,
    catalog: &Catalog,
    markets_client: &mut MarketsApiClient,
) -> Result<i32> {
    let market = markets_client.fetch_market_by_slug(&market_slug)?;

    let resolution = resolve_market(catalog, &market);
    let feed = resolution
        .feed
        .ok_or_else(|| anyhow!("market {market_slug} does not resolve to a feed"))?;

    run_listen(
        &feed,
        duration_secs.map(Duration::from_secs),
        format,
        stdout,
        out.as_deref(),
        Duration::from_secs(runtime.timeout),
        runtime.chainlink_secrets.as_ref(),
    )?;

    Ok(EXIT_OK)
}

fn execute_setup(runtime: &RuntimeConfig) -> Result<i32> {
    let existing = load_file_config(&runtime.config_path).unwrap_or_default();

    println!("limitless-feeds setup");
    println!("This saves config to {}", runtime.config_path.display());
    println!("Press Enter to keep the current value.\n");

    let api_url = prompt(
        "Limitless API URL",
        existing
            .api_url
            .as_deref()
            .unwrap_or(crate::constants::DEFAULT_API_URL),
    )?;
    let timeout_input = prompt(
        "HTTP timeout in seconds",
        &existing
            .timeout
            .unwrap_or(crate::constants::DEFAULT_TIMEOUT_SECS)
            .to_string(),
    )?;
    let timeout = timeout_input
        .parse::<u64>()
        .unwrap_or(crate::constants::DEFAULT_TIMEOUT_SECS);

    let api_key = prompt_secret_optional(
        "Limitless API key (optional; X-API-Key, usually starts with lmts_)",
        &existing.api_key,
    )?;

    let chainlink_client_id = prompt_secret_optional(
        "Chainlink DS client id (optional; provider account id)",
        &existing.chainlink_ds.client_id,
    )?;
    let chainlink_client_secret = prompt_secret_optional(
        "Chainlink DS client secret (optional; HMAC secret/password)",
        &existing.chainlink_ds.client_secret,
    )?;
    let chainlink_api_key = prompt_secret_optional(
        "Chainlink DS api key (optional; Authorization key, often UUID)",
        &existing.chainlink_ds.api_key,
    )?;

    let cfg = FileConfig {
        api_url: Some(api_url),
        timeout: Some(timeout),
        api_key,
        chainlink_ds: ChainlinkDsConfig {
            client_id: chainlink_client_id,
            client_secret: chainlink_client_secret,
            api_key: chainlink_api_key,
        },
    };

    save_file_config(&runtime.config_path, &cfg)?;
    println!("\nSaved config to {}", runtime.config_path.display());
    println!("Next:");
    println!("  - From this repo: `cargo run -- markets list`");
    println!("  - If installed globally: `limitless-feeds markets list`");
    Ok(EXIT_OK)
}

fn prompt(label: &str, default: &str) -> Result<String> {
    let mut stdout = io::stdout();
    write!(stdout, "{} [{}]: ", label, default).context("failed to write prompt")?;
    stdout.flush().context("failed to flush prompt")?;

    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .context("failed to read stdin")?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn prompt_secret_optional(label: &str, existing: &Option<String>) -> Result<Option<String>> {
    let mut stdout = io::stdout();
    let hint = if existing.is_some() {
        "[set; Enter=keep, -=clear]"
    } else {
        "[empty]"
    };
    write!(stdout, "{} {}: ", label, hint).context("failed to write prompt")?;
    stdout.flush().context("failed to flush prompt")?;

    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .context("failed to read stdin")?;
    let trimmed = input.trim();

    if trimmed.is_empty() {
        return Ok(existing.clone());
    }
    if trimmed == "-" {
        return Ok(None);
    }

    Ok(Some(trimmed.to_string()))
}

fn collect_health_targets(
    args: &HealthSmokeArgs,
    catalog: &Catalog,
    markets_client: &mut MarketsApiClient,
) -> Result<Vec<ResolvedFeed>> {
    let provider_filter = args.provider.as_ref().map(provider_arg_to_provider);

    if let Some(market_slug) = &args.market {
        let market = markets_client.fetch_market_by_slug(market_slug)?;

        let resolution = resolve_market(catalog, &market);
        let feed = resolution
            .feed
            .ok_or_else(|| anyhow!("market {market_slug} does not resolve to a feed"))?;
        return Ok(vec![feed]);
    }

    if args.active {
        let markets = active_markets(markets_client.fetch_feed_markets()?);
        let mut resolutions = resolve_markets(catalog, &markets);
        resolutions.retain(|r| r.feed.is_some());

        let mut dedupe: HashSet<(String, String)> = HashSet::new();
        let mut feeds = Vec::new();

        for resolution in resolutions {
            let Some(feed) = resolution.feed else {
                continue;
            };

            if let Some(provider_filter) = &provider_filter {
                if &feed.provider != provider_filter {
                    continue;
                }
            }

            let key = (feed.provider.to_string(), feed.feed_id.clone());
            if dedupe.insert(key) {
                feeds.push(feed);
            }
        }

        return Ok(feeds);
    }

    if let (Some(provider), Some(feed_id)) = (&args.provider, &args.feed_id) {
        let provider = provider_arg_to_provider(provider);

        if let Some(catalog_feed) = catalog.find_feed(&provider, feed_id) {
            return Ok(vec![ResolvedFeed {
                provider: catalog_feed.provider.clone(),
                feed_id: catalog_feed.feed_id.clone(),
                symbol: catalog_feed.symbol.clone(),
                decimals: catalog_feed.decimals,
                expected_update_ms: catalog_feed.expected_update_ms,
            }]);
        }

        return Ok(vec![ResolvedFeed {
            provider,
            feed_id: feed_id.clone(),
            symbol: feed_id.clone(),
            decimals: 8,
            expected_update_ms: None,
        }]);
    }

    Err(anyhow!(
        "invalid health smoke invocation: use --market, or --provider with --feed-id, or --active"
    ))
}

fn active_markets(markets: Vec<Market>) -> Vec<Market> {
    markets
        .into_iter()
        .filter(|m| is_active_market_status(&m.status))
        .collect()
}

fn feed_matches(feed: &FeedEntry, args: &FeedsListArgs) -> bool {
    if let Some(provider) = &args.provider {
        if feed.provider != provider_arg_to_provider(provider) {
            return false;
        }
    }

    if let Some(symbol) = &args.symbol {
        if !feed.symbol.eq_ignore_ascii_case(symbol)
            && !feed.aliases.iter().any(|a| a.eq_ignore_ascii_case(symbol))
        {
            return false;
        }
    }

    if let Some(asset) = &args.asset {
        let asset = asset.to_ascii_uppercase();
        let base = feed
            .symbol
            .split('/')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if base != asset {
            return false;
        }
    }

    true
}

fn filter_resolutions(resolutions: &mut Vec<MarketResolution>, args: &MarketsListArgs) {
    if !matches!(args.asset_class, AssetClassFilter::All) {
        resolutions.retain(|r| match args.asset_class {
            AssetClassFilter::Crypto => r.asset_class.eq_ignore_ascii_case("crypto"),
            AssetClassFilter::Financial => r.asset_class.eq_ignore_ascii_case("financial"),
            AssetClassFilter::All => true,
        });
    }

    if !args.timeframe.eq_ignore_ascii_case("all") {
        resolutions.retain(|r| {
            r.timeframe
                .as_deref()
                .map(|t| t.eq_ignore_ascii_case(&args.timeframe))
                .unwrap_or(false)
        });
    }

    if !matches!(args.source, SourceFilter::All) {
        resolutions.retain(|r| match args.source {
            SourceFilter::Pyth => r.resolution_source.to_string() == "PYTH",
            SourceFilter::ChainlinkDs => r.resolution_source.to_string() == "CHAINLINK_DS",
            SourceFilter::Binance => r.resolution_source.to_string() == "BINANCE",
            SourceFilter::All => true,
        });
    }

    if let Some(asset) = &args.asset {
        let asset = asset.to_ascii_uppercase();
        resolutions.retain(|r| {
            r.asset
                .as_deref()
                .map(|a| a.to_ascii_uppercase().contains(&asset))
                .unwrap_or(false)
                || r.feed
                    .as_ref()
                    .map(|f| f.symbol.to_ascii_uppercase().contains(&asset))
                    .unwrap_or(false)
        });
    }

    if matches!(args.only, Some(MarketsOnlyFilter::Unresolved)) {
        resolutions.retain(|r| r.needs_attention());
    }
}

fn print_markets_list_table(resolutions: &[MarketResolution]) {
    let headers = [
        "Slug",
        "Title",
        "Q. Price",
        "Asset Class",
        "Asset",
        "Timeframe",
        "Deadline",
        "Source",
        "Feed ID",
    ];

    let rows = resolutions
        .iter()
        .map(|r| {
            vec![
                r.market_slug.clone(),
                r.title
                    .as_deref()
                    .map(|t| truncate(t, 50))
                    .unwrap_or_else(|| "-".to_string()),
                r.question_price
                    .clone()
                    .unwrap_or_else(|| "-".to_string()),
                r.asset_class.clone(),
                r.asset.clone().unwrap_or_else(|| "-".to_string()),
                r.timeframe.clone().unwrap_or_else(|| "-".to_string()),
                r.deadline.clone().unwrap_or_else(|| "-".to_string()),
                r.resolution_source.to_string(),
                r.feed
                    .as_ref()
                    .map(|f| truncate(&f.feed_id, 16))
                    .unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect::<Vec<_>>();

    print_table(&headers, &rows);
}

fn print_health_reports_table(reports: &[HealthReport]) {
    let headers = [
        "Provider",
        "Symbol",
        "Feed ID",
        "Status",
        "First (ms)",
        "P95 Interval (ms)",
        "Age (ms)",
        "Reconnects",
        "Gaps",
        "OutOfOrder",
        "Reason",
    ];

    let rows = reports
        .iter()
        .map(|r| {
            vec![
                r.provider.to_string(),
                r.symbol.clone(),
                truncate(&r.feed_id, 40),
                r.status.to_string(),
                r.time_to_first_update_ms
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                r.update_interval_ms_p95
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                r.last_update_age_ms
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                r.reconnects.to_string(),
                r.gaps.to_string(),
                r.out_of_order.to_string(),
                r.reason.clone().unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect::<Vec<_>>();

    print_table(&headers, &rows);
}

fn explain_resolution(resolution: &MarketResolution) -> String {
    match resolution.confidence {
        MatchConfidence::ExactOverride => "matched via catalog/overrides.json".to_string(),
        MatchConfidence::OracleMetadata => {
            "resolved from the market's priceOracleMetadata (authoritative chartSource)".to_string()
        }
        MatchConfidence::SymbolMatch => "matched via normalized market symbol/asset".to_string(),
        MatchConfidence::HeuristicMatch => {
            "matched heuristically from market slug/title ticker token".to_string()
        }
        MatchConfidence::Unresolved => resolution
            .reason
            .clone()
            .unwrap_or_else(|| "unresolved".to_string()),
    }
}

fn provider_arg_to_provider(provider: &ProviderArg) -> Provider {
    match provider {
        ProviderArg::Pyth => Provider::Pyth,
        ProviderArg::ChainlinkDs => Provider::ChainlinkDs,
        ProviderArg::Binance => Provider::Binance,
    }
}

fn parse_provider_feed_key(key: &str) -> Result<(Provider, String)> {
    let mut parts = key.splitn(2, ':');
    let provider = parts
        .next()
        .ok_or_else(|| anyhow!("invalid feed key {key}, expected provider:feed_id"))?;
    let feed_id = parts
        .next()
        .ok_or_else(|| anyhow!("invalid feed key {key}, expected provider:feed_id"))?;

    let provider = Provider::from_str_lossy(provider).ok_or_else(|| {
        anyhow!("unknown provider {provider}, expected pyth|chainlink_ds|binance")
    })?;

    Ok((provider, feed_id.to_string()))
}
