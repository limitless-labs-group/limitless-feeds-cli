pub mod catalog;
pub mod cli;
pub mod client;
pub mod commands;
pub mod config;
pub mod constants;
pub mod health;
pub mod listen;
pub mod models;
pub mod output;
pub mod providers;
pub mod resolver;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn execute(cli: cli::Cli) -> anyhow::Result<i32> {
    commands::execute(cli)
}
