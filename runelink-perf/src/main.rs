//! Measures what users wait for on real hosts with a lot of data: how long
//! each operation takes, and what it asks of the database. Run it with
//! `make perf`.

mod client;
mod host;
mod proxy;
mod scenarios;

use std::{
    error::Error,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

use crate::{client::Client, host::PerfHost, scenarios::Measurement};

#[derive(Parser)]
struct Args {
    /// `runelink-server` binaries to measure and compare
    #[arg(required = true)]
    binaries: Vec<PathBuf>,
    /// Milliseconds the database takes to answer, as a remote one would
    #[arg(long, default_value_t = 5)]
    latency: u64,
    /// Only measure the operations whose names contain this
    #[arg(long, default_value = "")]
    only: String,
    /// List the statements each operation runs
    #[arg(long)]
    statements: bool,
    /// Keep the hosts running for a web client instead of measuring them
    #[arg(long)]
    serve: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let mut runs = Vec::new();
    let mut terminate = signal(SignalKind::terminate())?;
    for binary in &args.binaries {
        eprintln!("Measuring {}", binary.display());
        let mut home = PerfHost::new()?;
        let mut peer = PerfHost::new()?;
        let run = tokio::select! {
            run = run(&args, binary, &mut home, &mut peer) => run,
            _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
            _ = terminate.recv() => Err("terminated".into()),
        };
        // Both clean up even if one fails
        let stopped = (home.stop().await, peer.stop().await);
        runs.push(run?);
        stopped.0?;
        stopped.1?;
    }
    print(&args, &runs);
    Ok(())
}

async fn run(
    args: &Args,
    binary: &Path,
    home: &mut PerfHost,
    peer: &mut PerfHost,
) -> Result<Vec<Measurement>, Box<dyn Error>> {
    let latency = Duration::from_millis(args.latency);
    home.start(binary, latency).await?;
    peer.start(binary, latency).await?;
    // Its password hash is the one the seeded users get
    Client::sign_up(&home.host, "alice").await?;
    home.seed(100).await?;
    peer.seed(5).await?;
    if args.serve {
        println!(
            "Log in to {} as alice or user1 to user5000, with the password \
             {:?}",
            home.host,
            client::PASSWORD
        );
        std::future::pending::<()>().await;
    }
    scenarios::measure(home, peer, &args.only).await
}

/// Prints a Markdown table, to quote in pull requests.
fn print(args: &Args, runs: &[Vec<Measurement>]) {
    println!(
        "| Operation | p50 ms | p95 ms | CPU ms | Round trips | Statements | \
         Connections | Per second |"
    );
    println!("|{}", " --- |".repeat(8));
    for (index, last) in runs[runs.len() - 1].iter().enumerate() {
        let cell = |value: fn(&Measurement) -> f64| {
            let values: Vec<_> = runs
                .iter()
                .map(|run| format!("{:.1}", value(&run[index])))
                .collect();
            values.join(" → ")
        };
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            last.name,
            cell(|m| m.percentile(50)),
            cell(|m| m.percentile(95)),
            cell(|m| m.cpu.as_secs_f64() * 1000.0 / m.times.len() as f64),
            cell(|m| m.per_operation(m.counts.round_trips)),
            cell(|m| m.per_operation(m.counts.statements.values().sum())),
            cell(|m| m.per_operation(m.counts.connections)),
            cell(|m| m.times.len() as f64 / m.elapsed.as_secs_f64()),
        );
    }
    if !args.statements {
        return;
    }
    for (binary, run) in args.binaries.iter().zip(runs) {
        for measurement in run {
            let binary = binary.display();
            println!("\n{}, per operation of {binary}:\n", measurement.name);
            for (statement, count) in &measurement.counts.statements {
                let statement: String = statement.chars().take(160).collect();
                println!(
                    "- {:.1}: `{statement}`",
                    measurement.per_operation(*count)
                );
            }
        }
    }
}
