use clap::Parser;

use limitless_feeds_cli::cli::Cli;

fn main() {
    let cli = Cli::parse();

    match limitless_feeds_cli::execute(cli) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("Error: {:#}", err);
            std::process::exit(1);
        }
    }
}
