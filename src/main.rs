use clap::Parser;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    ripstack::cli::run(ripstack::cli::Cli::parse()).await
}
