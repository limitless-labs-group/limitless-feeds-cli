use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::thread;
use std::time::{Duration, Instant};

use crate::cli::StreamFormat;
use crate::models::{ChainlinkSecrets, PriceUpdate, ResolvedFeed};
use crate::providers::ProviderClient;

pub fn run_listen(
    feed: &ResolvedFeed,
    duration: Option<Duration>,
    format: StreamFormat,
    stdout: bool,
    out_file: Option<&str>,
    timeout: Duration,
    chainlink_secrets: Option<&ChainlinkSecrets>,
) -> Result<()> {
    let client = ProviderClient::new(timeout)?;
    let interval =
        Duration::from_millis(feed.expected_update_ms.unwrap_or(1_000).clamp(250, 5_000));

    let mut writer = if let Some(path) = out_file {
        Some(BufWriter::new(File::create(path).with_context(|| {
            format!("failed to create output file {path}")
        })?))
    } else {
        None
    };

    let start = Instant::now();
    let mut collected: Vec<PriceUpdate> = Vec::new();

    loop {
        if let Some(limit) = duration {
            if start.elapsed() >= limit {
                break;
            }
        }

        let loop_started = Instant::now();
        match client.fetch_update(feed, chainlink_secrets) {
            Ok(update) => {
                let line = serde_json::to_string(&update).context("failed to serialize update")?;
                if stdout && matches!(format, StreamFormat::Ndjson) {
                    println!("{}", line);
                }
                if let Some(file) = writer.as_mut() {
                    writeln!(file, "{}", line).context("failed to write update line")?;
                }
                if matches!(format, StreamFormat::Json) {
                    collected.push(update);
                }
            }
            Err(err) => {
                eprintln!(
                    "listen update error for {}:{}: {err}",
                    feed.provider, feed.feed_id
                );
            }
        }

        let spent = loop_started.elapsed();
        if spent < interval {
            thread::sleep(interval - spent);
        }
    }

    if let Some(file) = writer.as_mut() {
        file.flush().context("failed to flush output file")?;
    }

    if stdout && matches!(format, StreamFormat::Json) {
        println!("{}", serde_json::to_string_pretty(&collected)?);
    }

    Ok(())
}

pub fn run_replay(path: &str, speed: f64) -> Result<()> {
    if speed <= 0.0 {
        return Err(anyhow!("--speed must be greater than 0"));
    }

    let file = File::open(path).with_context(|| format!("failed to open input file {path}"))?;
    let reader = BufReader::new(file);

    let mut events: Vec<PriceUpdate> = Vec::new();
    for line in reader.lines() {
        let line = line.context("failed to read replay input line")?;
        if line.trim().is_empty() {
            continue;
        }
        let update = serde_json::from_str::<PriceUpdate>(&line)
            .with_context(|| format!("failed to parse replay line: {line}"))?;
        events.push(update);
    }

    if events.is_empty() {
        return Ok(());
    }

    for (idx, event) in events.iter().enumerate() {
        if idx > 0 {
            let prev = &events[idx - 1];
            let delta = datetime_delta(prev.observed_at, event.observed_at);
            if delta > Duration::from_millis(0) {
                let scaled = Duration::from_secs_f64(delta.as_secs_f64() / speed);
                thread::sleep(scaled);
            }
        }

        println!("{}", serde_json::to_string(event)?);
    }

    Ok(())
}

fn datetime_delta(previous: DateTime<Utc>, next: DateTime<Utc>) -> Duration {
    let millis = next.timestamp_millis() - previous.timestamp_millis();
    if millis <= 0 {
        Duration::from_millis(0)
    } else {
        Duration::from_millis(millis as u64)
    }
}
