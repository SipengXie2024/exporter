use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use exporter::backfill::load_bytecode_backfill;
use exporter::block_hashes::write_block_hashes_bin;
use exporter::chains::ChainKind;
use exporter::orchestrator::{run_orchestrator, OrchestratorConfig};
use exporter::rpc::RpcClient;
use tracing_subscriber::{fmt, EnvFilter};

#[derive(Parser, Debug)]
#[command(
    name = "exporter",
    version,
    about = "Export prestate and block data for mvcache-validate"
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

    /// Bytecode-only mode: skip eth_getBlockByNumber, raw_tx fetch, blocks_json,
    /// authorizations and block_hashes. Only call debug_traceBlockByNumber and
    /// write a minimal `states/{N}.bin` containing the block's bytecode set with
    /// empty accounts/storage. Useful for cheaply extending an existing corpus's
    /// bytecode coverage when the per-block prestate is not needed.
    #[arg(long, default_value_t = false, conflicts_with = "txs_only")]
    codes_only: bool,

    /// Transaction-only mode: only call eth_getBlockByNumber and write
    /// `txs/{N}.bin`. Does not trace blocks or write states/headers/raw_txs.
    #[arg(long, default_value_t = false)]
    txs_only: bool,

    /// Full prestate mode, but skip eth_getRawTransactionByHash and raw_txs output.
    /// This preserves account/code_hash mappings for analysis when historical raw
    /// transaction endpoints are incomplete.
    #[arg(long, default_value_t = false)]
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
    };

    let report = run_orchestrator(client.clone(), &cli.output_dir, cfg, backfill).await?;
    if report.permanent_failures > 0 {
        println!(
            "completed={} permanent_failures={} block_hashes=0",
            report.completed, report.permanent_failures
        );
        std::process::exit(1);
    }

    let block_hash_count = if codes_only || txs_only {
        0
    } else {
        write_block_hashes_bin(&client, &cli.output_dir, cli.start, end).await?
    };
    println!(
        "completed={} permanent_failures={} block_hashes={}",
        report.completed, report.permanent_failures, block_hash_count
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
    fn parses_txs_only_flag() {
        let cli = Cli::try_parse_from([
            "exporter",
            "--chain",
            "base",
            "--start",
            "38004930",
            "--count",
            "1",
            "--output-dir",
            "/tmp/exporter-smoke-base",
            "--txs-only",
        ]);

        assert!(cli.is_ok(), "--txs-only should parse successfully");
    }
}
