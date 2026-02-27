use chrono::Utc;
use std::cmp;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::constants::{EXIT_FAIL, EXIT_OK, EXIT_WARN};
use crate::models::{ChainlinkSecrets, HealthReport, HealthStatus, ResolvedFeed};
use crate::providers::ProviderClient;

pub fn smoke_feed(
    feed: &ResolvedFeed,
    duration: Duration,
    timeout: Duration,
    chainlink_secrets: Option<&ChainlinkSecrets>,
) -> HealthReport {
    let client = match ProviderClient::new(timeout) {
        Ok(client) => client,
        Err(err) => {
            return HealthReport {
                provider: feed.provider.clone(),
                feed_id: feed.feed_id.clone(),
                symbol: feed.symbol.clone(),
                status: HealthStatus::Fail,
                time_to_first_update_ms: None,
                update_interval_ms_p50: None,
                update_interval_ms_p95: None,
                last_update_age_ms: None,
                reconnects: 0,
                gaps: 0,
                out_of_order: 0,
                reason: Some(format!("failed to initialize provider client: {err}")),
            };
        }
    };

    let expected_ms = feed.expected_update_ms.unwrap_or(1000).clamp(250, 5_000);
    let sample_interval = Duration::from_millis(expected_ms);
    let start = Instant::now();

    let mut first_update_ms: Option<u64> = None;
    let mut arrival_samples: Vec<u64> = Vec::new();
    let mut publish_times: Vec<i64> = Vec::new();
    let mut reconnects: u32 = 0;
    let mut gaps: u32 = 0;
    let mut out_of_order: u32 = 0;
    let mut last_error: Option<String> = None;
    let mut had_error_streak = false;

    while start.elapsed() < duration {
        let loop_started = Instant::now();
        match client.fetch_update(feed, chainlink_secrets) {
            Ok(update) => {
                let elapsed_ms = start.elapsed().as_millis() as u64;
                if first_update_ms.is_none() {
                    first_update_ms = Some(elapsed_ms);
                }

                if had_error_streak {
                    reconnects += 1;
                    had_error_streak = false;
                }

                arrival_samples.push(elapsed_ms);
                let publish_ms = update.observed_at.timestamp_millis();
                if let Some(prev) = publish_times.last() {
                    if publish_ms < *prev {
                        out_of_order += 1;
                    }
                    if publish_ms - *prev > (expected_ms as i64 * 2) {
                        gaps += 1;
                    }
                }
                publish_times.push(publish_ms);
            }
            Err(err) => {
                last_error = Some(err.to_string());
                had_error_streak = true;
            }
        }

        let spent = loop_started.elapsed();
        if spent < sample_interval {
            thread::sleep(sample_interval - spent);
        }
    }

    let intervals = compute_intervals(&arrival_samples);
    let p50 = percentile_u64(&intervals, 50.0);
    let p95 = percentile_u64(&intervals, 95.0);
    let last_update_age_ms = publish_times
        .last()
        .map(|t| (Utc::now().timestamp_millis() - *t).max(0) as u64);

    let mut status = HealthStatus::Ok;
    let mut reason: Option<String> = None;

    if first_update_ms.is_none() {
        status = HealthStatus::Fail;
        reason =
            Some(last_error.unwrap_or_else(|| "no update received within duration".to_string()));
    } else {
        let stale_limit = expected_ms * 5;
        let interval_warn = p95.map(|p| p > stale_limit).unwrap_or(false);
        let stale_warn = last_update_age_ms
            .map(|age| age > stale_limit)
            .unwrap_or(false);

        if interval_warn || stale_warn || gaps > 0 || out_of_order > 0 || reconnects > 0 {
            status = HealthStatus::Warn;
            reason = Some("observed timing irregularities during smoke window".to_string());
        }
    }

    HealthReport {
        provider: feed.provider.clone(),
        feed_id: feed.feed_id.clone(),
        symbol: feed.symbol.clone(),
        status,
        time_to_first_update_ms: first_update_ms,
        update_interval_ms_p50: p50,
        update_interval_ms_p95: p95,
        last_update_age_ms,
        reconnects,
        gaps,
        out_of_order,
        reason,
    }
}

pub fn smoke_many(
    feeds: Vec<ResolvedFeed>,
    duration: Duration,
    timeout: Duration,
    concurrency: usize,
    chainlink_secrets: Option<ChainlinkSecrets>,
) -> Vec<HealthReport> {
    if feeds.is_empty() {
        return Vec::new();
    }

    let worker_count = cmp::min(feeds.len(), cmp::max(1, concurrency));
    let queue = Arc::new(Mutex::new(VecDeque::from(feeds)));
    let reports: Arc<Mutex<Vec<HealthReport>>> = Arc::new(Mutex::new(Vec::new()));

    let mut handles = Vec::new();
    for _ in 0..worker_count {
        let queue = Arc::clone(&queue);
        let reports = Arc::clone(&reports);
        let chainlink_secrets = chainlink_secrets.clone();

        let handle = thread::spawn(move || loop {
            let feed = {
                let mut locked = queue.lock().expect("queue mutex poisoned");
                locked.pop_front()
            };

            let Some(feed) = feed else {
                break;
            };

            let report = smoke_feed(&feed, duration, timeout, chainlink_secrets.as_ref());
            reports.lock().expect("reports mutex poisoned").push(report);
        });

        handles.push(handle);
    }

    for handle in handles {
        let _ = handle.join();
    }

    let mut out = reports.lock().expect("reports mutex poisoned").clone();
    out.sort_by(|a, b| {
        a.provider
            .as_str()
            .cmp(b.provider.as_str())
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.feed_id.cmp(&b.feed_id))
    });
    out
}

pub fn aggregate_health_exit_code(reports: &[HealthReport]) -> i32 {
    if reports
        .iter()
        .any(|r| matches!(r.status, HealthStatus::Fail))
    {
        EXIT_FAIL
    } else if reports
        .iter()
        .any(|r| matches!(r.status, HealthStatus::Warn))
    {
        EXIT_WARN
    } else {
        EXIT_OK
    }
}

fn compute_intervals(samples: &[u64]) -> Vec<u64> {
    if samples.len() < 2 {
        return Vec::new();
    }

    samples
        .windows(2)
        .map(|window| window[1].saturating_sub(window[0]))
        .collect()
}

fn percentile_u64(values: &[u64], pct: f64) -> Option<u64> {
    if values.is_empty() {
        return None;
    }

    let mut sorted = values.to_vec();
    sorted.sort_unstable();

    let idx = ((pct / 100.0) * ((sorted.len() - 1) as f64)).round() as usize;
    sorted.get(idx).copied()
}
