#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;
use sorane_okfc::{Bundle, SearchOptions};

#[derive(Parser)]
#[command(about, version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show container metadata and counts, or read a concept by its ID.
    Inspect {
        bundle: PathBuf,
        #[arg(long)]
        concept: Option<String>,
    },
    /// Search a container's packaged full-text index.
    Search {
        bundle: PathBuf,
        query: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
        #[arg(long = "type")]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        include_deprecated: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sorane-okfc: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Inspect { bundle, concept } => {
            let bundle = Bundle::open(bundle)?;
            if let Some(id) = concept {
                let concept = bundle.concept(&id)?.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("concept {id:?} not found"))
                })?;
                print_json(&concept)?;
            } else {
                print_json(&bundle.inspect()?)?;
            }
        }
        Command::Search {
            bundle,
            query,
            limit,
            kind,
            tag,
            include_deprecated,
        } => {
            let bundle = Bundle::open(bundle)?;
            let hits = bundle.search(
                &query,
                &SearchOptions {
                    limit,
                    kind: kind.as_deref(),
                    tag: tag.as_deref(),
                    include_deprecated,
                    ..SearchOptions::default()
                },
            )?;
            print_json(&hits)?;
        }
    }
    Ok(())
}

fn print_json(value: &impl Serialize) -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}
