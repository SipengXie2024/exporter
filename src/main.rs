use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use exporter::backfill::load_bytecode_backfill;
use exporter::block_hashes::write_block_hashes_bin;
use exporter::block_meta_aux::write_block_meta_aux_bin;
use exporter::chains::ChainKind;
use exporter::orchestrator::{run_orchestrator, OrchestratorConfig};
use exporter::rpc::RpcClient;
use exporter::schema::StateFormat;
use tracing_subscriber::{fmt, EnvFilter};

#[derive(Parser, Debug)]
#[command(
    name = "exporter",
    version,
    about = "Export Ethereum prestate and block data for authdb-evm-bench"
)]
struct Cli {
    #[arg(long, value_enum)]
    chain: ChainKind,

    #[arg(long, alias = "start-block")]
    start: u64,

    #[arg(long, alias = "block-count", conflicts_with = "end")]
    count: Option<u64>,

    #[arg(long, conflicts_with = "count")]
    end: Option<u64>,

    #[arg(long)]
    output_dir: PathBuf,

    #[arg(long, hide_env_values = true)]
    rpc_url: Option<String>,

    #[arg(long, hide_env_values = true)]
    raw_tx_rpc_url: Option<String>,

    #[arg(long, default_value_t = 4)]
    threads: usize,

    #[arg(long, default_value_t = 5)]
    max_retries: u32,

    #[arg(long, default_value_t = 500)]
    backoff_base_ms: u64,

    #[arg(long, default_value_t = 5)]
    consecutive_failure_abort: u32,

    #[arg(long)]
    bytecode_backfill: Option<PathBuf>,

    /// Unsupported legacy mode; rejected by this authdb-evm-bench branch.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with = "txs_only",
        hide = true
    )]
    codes_only: bool,

    /// Unsupported legacy mode; rejected by this authdb-evm-bench branch.
    #[arg(long, default_value_t = false, hide = true)]
    txs_only: bool,

    /// Unsupported legacy mode; rejected by this authdb-evm-bench branch.
    #[arg(long, default_value_t = false, hide = true)]
    skip_raw_txs: bool,

    #[arg(long, default_value = "info")]
    log_level: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&cli.log_level));
    fmt().with_env_filter(filter).init();

    let end = resolve_end(cli.start, cli.count, cli.end)?;
    if cli.chain != ChainKind::Ethereum {
        return Err("authdb-evm-bench export supports --chain ethereum only".into());
    }
    let chain = cli.chain.build();
    let rpc_url = match cli.rpc_url {
        Some(url) => url,
        None => chain.default_rpc_url()?,
    };
    let raw_tx_rpc_url = cli
        .raw_tx_rpc_url
        .or_else(|| chain.default_raw_tx_rpc_url())
        .unwrap_or_else(|| rpc_url.clone());
    let client = Arc::new(RpcClient::with_raw_tx_url(
        rpc_url,
        raw_tx_rpc_url,
        chain.clone(),
    ));
    let backfill = cli
        .bytecode_backfill
        .as_deref()
        .map(load_bytecode_backfill)
        .transpose()?
        .map(Arc::new);

    let codes_only = cli.codes_only;
    let txs_only = cli.txs_only;
    if codes_only || txs_only || cli.skip_raw_txs {
        return Err("authdb-evm-bench export requires full export with raw_txs enabled".into());
    }
    let state_format = StateFormat::AuthdbEvmBench;
    let cfg = OrchestratorConfig {
        start_block: cli.start,
        end_block: end,
        threads: cli.threads,
        max_retries: cli.max_retries,
        backoff_base_ms: cli.backoff_base_ms,
        consecutive_failure_abort: cli.consecutive_failure_abort,
        codes_only,
        txs_only,
        skip_raw_txs: cli.skip_raw_txs,
        state_format,
    };

    let report = run_orchestrator(client.clone(), &cli.output_dir, cfg, backfill).await?;
    if report.permanent_failures > 0 {
        println!(
            "completed={} permanent_failures={} block_hashes=0",
            report.completed, report.permanent_failures
        );
        std::process::exit(1);
    }

    let (block_hash_count, block_meta_aux_count) = if codes_only || txs_only {
        (0, 0)
    } else {
        let block_hash_count =
            write_block_hashes_bin(&client, &cli.output_dir, cli.start, end).await?;
        let block_meta_aux_count =
            write_block_meta_aux_bin(&client, &cli.output_dir, cli.start, end).await?;
        (block_hash_count, block_meta_aux_count)
    };
    println!(
        "completed={} permanent_failures={} block_hashes={} block_meta_aux={}",
        report.completed, report.permanent_failures, block_hash_count, block_meta_aux_count
    );

    let errors_log = cli.output_dir.join("errors.log");
    if errors_log.exists() {
        let len = std::fs::metadata(&errors_log)?.len();
        if len > 0 {
            eprintln!("errors.log has entries ({len} bytes); exit non-zero");
            std::process::exit(1);
        }
    }
    Ok(())
}

fn resolve_end(start: u64, count: Option<u64>, end: Option<u64>) -> Result<u64, String> {
    match (count, end) {
        (Some(0), None) => Err("--count must be greater than zero".into()),
        (Some(count), None) => start
            .checked_add(count - 1)
            .ok_or_else(|| "start + count overflows u64".into()),
        (None, Some(end)) if end >= start => Ok(end),
        (None, Some(_)) => Err("--end must be >= --start".into()),
        (None, None) => Err("provide exactly one of --count or --end".into()),
        (Some(_), Some(_)) => Err("provide exactly one of --count or --end".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ethereum_full_export_args() {
        let cli = Cli::try_parse_from([
            "exporter",
            "--chain",
            "ethereum",
            "--start",
            "13000000",
            "--count",
            "1",
            "--output-dir",
            "/tmp/exporter-authdb-smoke",
        ])
        .unwrap();

        assert_eq!(cli.chain, ChainKind::Ethereum);
        assert!(!cli.codes_only);
        assert!(!cli.txs_only);
        assert!(!cli.skip_raw_txs);
    }
}
