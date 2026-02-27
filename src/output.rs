use anyhow::Result;
use clap::ValueEnum;
use serde::Serialize;

#[derive(Clone, Debug, ValueEnum)]
pub enum OutputFormat {
    Table,
    Json,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Table => write!(f, "table"),
            Self::Json => write!(f, "json"),
        }
    }
}

pub fn print_json<T: Serialize>(data: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(data)?);
    Ok(())
}

pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    if headers.is_empty() {
        println!("No columns.");
        return;
    }

    if rows.is_empty() {
        println!("No results.");
        return;
    }

    let mut widths = headers
        .iter()
        .map(|h| h.chars().count())
        .collect::<Vec<_>>();
    for row in rows {
        for (idx, value) in row.iter().enumerate() {
            if idx < widths.len() {
                widths[idx] = widths[idx].max(value.chars().count());
            }
        }
    }

    print_border('┌', '┬', '┐', &widths);
    print_row(
        headers
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .as_slice(),
        &widths,
    );
    print_border('├', '┼', '┤', &widths);
    for row in rows {
        print_row(row, &widths);
    }
    print_border('└', '┴', '┘', &widths);
}

pub fn print_detail(rows: Vec<(&str, String)>) {
    let headers = ["Field", "Value"];
    let table_rows = rows
        .into_iter()
        .map(|(field, value)| vec![field.to_string(), value])
        .collect::<Vec<_>>();
    print_table(&headers, &table_rows);
}

pub fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }

    let mut out = value
        .chars()
        .take(max.saturating_sub(3))
        .collect::<String>();
    out.push_str("...");
    out
}

fn print_border(left: char, middle: char, right: char, widths: &[usize]) {
    print!("{}", left);
    for (idx, width) in widths.iter().enumerate() {
        for _ in 0..(*width + 2) {
            print!("─");
        }
        if idx + 1 == widths.len() {
            print!("{}", right);
        } else {
            print!("{}", middle);
        }
    }
    println!();
}

fn print_row(values: &[String], widths: &[usize]) {
    print!("│");
    for (idx, width) in widths.iter().enumerate() {
        let value = values.get(idx).cloned().unwrap_or_default();
        let pad = width.saturating_sub(value.chars().count());
        print!(" {}{} │", value, " ".repeat(pad));
    }
    println!();
}
