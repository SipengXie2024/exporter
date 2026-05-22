use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{info, warn};

use crate::backfill::BytecodeBackfill;
use crate::rpc::{RpcClient, RpcError};
use crate::schema::{
    AuthdbCacheSnapshotOnDisk, BlockAuthorizationsBin, BlockBin, BlockHeaderBin, CacheSnapshotRaw,
    RawTxsBin, StateFormat,
};
use crate::tracer::{frames_to_codes_only, frames_to_snapshot, TraceError};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct OrchestratorConfig {
    pub start_block: u64,
    pub end_block: u64,
    pub threads: usize,
    pub max_retries: u32,
    pub backoff_base_ms: u64,
    pub consecutive_failure_abort: u32,
    /// When true: skip eth_getBlockByNumber + eth_getRawTransactionByHash entirely;
    /// only call debug_traceBlockByNumber and write a minimal `states/{N}.bin`
    /// containing the block's bytecode set with empty accounts/storage. Used to
    /// extend an existing corpus's bytecode coverage at minimum CU.
    pub codes_only: bool,
    /// Transaction-only mode: only write `txs/{N}.bin` from eth_getBlockByNumber.
    /// Does not trace blocks or write states/headers/raw_txs/block_json/authorizations.
    pub txs_only: bool,
    /// In full prestate mode, skip raw transaction fetch/output. The state cache,
    /// tx summary, header, authorizations and block JSON are still written.
    pub skip_raw_txs: bool,
    /// On-disk format for `states/{N}.bin`. The default preserves the native
    /// revm-octopus schema; `AuthdbEvmBench` writes the legacy vec/raw-bytecode
    /// schema consumed by authenticated-storage-benchmarks/authdb-evm-bench.
    pub state_format: StateFormat,
}

#[derive(Debug)]
pub struct OrchestratorReport {
    pub completed: usize,
    pub permanent_failures: usize,
}

#[derive(Debug, Error)]
pub enum OrchestratorError {
    #[error("schema mismatch: expected {expected}, got {got}")]
    SchemaMismatch { expected: u32, got: u32 },
    #[error("manifest range mismatch: existing chain/start/end = {existing:?}, requested = {requested:?}")]
    ManifestMismatch {
        existing: (u64, u64, u64),
        requested: (u64, u64, u64),
    },
    #[error("state format mismatch: existing={existing:?}, requested={requested:?}")]
    StateFormatMismatch {
        existing: StateFormat,
        requested: StateFormat,
    },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error(transparent)]
    Trace(#[from] TraceError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("validation: {0}")]
    Validation(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    #[serde(default = "StateFormat::default_manifest_value")]
    pub state_format: StateFormat,
    pub chain_id: u64,
    pub start_block: u64,
    pub end_block: u64,
    pub last_completed: Option<u64>,
    pub extractor_git_commit: String,
    pub generated_at: String,
}

impl Manifest {
    fn new(
        chain_id: u64,
        start_block: u64,
        end_block: u64,
        state_format: StateFormat,
        git_commit: String,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            state_format,
            chain_id,
            start_block,
            end_block,
            last_completed: None,
            extractor_git_commit: git_commit,
            generated_at: unix_timestamp_string(),
        }
    }

    fn load(path: &Path) -> std::io::Result<Self> {
        let raw = std::fs::read(path)?;
        serde_json::from_slice(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        atomic_write_bytes(path, &bytes, "json.tmp")
    }
}

pub async fn run_orchestrator(
    client: Arc<RpcClient>,
    output_dir: &Path,
    cfg: OrchestratorConfig,
    backfill: Option<Arc<BytecodeBackfill>>,
) -> Result<OrchestratorReport, OrchestratorError> {
    create_output_dirs(output_dir, cfg.codes_only, cfg.txs_only)?;

    let manifest_path = output_dir.join("manifest.json");
    let mut manifest = if manifest_path.exists() {
        let manifest = Manifest::load(&manifest_path)?;
        if manifest.schema_version != SCHEMA_VERSION {
            return Err(OrchestratorError::SchemaMismatch {
                expected: SCHEMA_VERSION,
                got: manifest.schema_version,
            });
        }
        let existing = (manifest.chain_id, manifest.start_block, manifest.end_block);
        let requested = (client.chain().chain_id(), cfg.start_block, cfg.end_block);
        if existing != requested {
            return Err(OrchestratorError::ManifestMismatch {
                existing,
                requested,
            });
        }
        if manifest.state_format != cfg.state_format {
            return Err(OrchestratorError::StateFormatMismatch {
                existing: manifest.state_format,
                requested: cfg.state_format,
            });
        }
        manifest
    } else {
        Manifest::new(
            client.chain().chain_id(),
            cfg.start_block,
            cfg.end_block,
            cfg.state_format,
            git_commit_hash().unwrap_or_else(|| "unknown".into()),
        )
    };
    manifest.save_atomic(&manifest_path)?;

    let mut errors_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(output_dir.join("errors.log"))?;

    let mut completed = 0usize;
    let mut permanent_failures = 0usize;
    let mut consecutive_failures = 0u32;
    let total = (cfg.end_block - cfg.start_block + 1) as usize;

    let codes_only = cfg.codes_only;
    let txs_only = cfg.txs_only;
    let stream = futures::stream::iter(cfg.start_block..=cfg.end_block)
        .map(|block| {
            let client = client.clone();
            let output_dir = output_dir.to_path_buf();
            let backfill = backfill.clone();
            let cfg = cfg.clone();
            async move {
                let result = if codes_only {
                    process_block_codes_only_with_retry(&client, &output_dir, block, &cfg, backfill)
                        .await
                } else if txs_only {
                    process_block_txs_only_with_retry(&client, &output_dir, block, &cfg).await
                } else {
                    process_block_with_retry(&client, &output_dir, block, &cfg, backfill).await
                };
                (block, result)
            }
        })
        .buffer_unordered(cfg.threads.max(1));
    futures::pin_mut!(stream);

    while let Some((block, result)) = stream.next().await {
        match result {
            Ok(status) => {
                consecutive_failures = 0;
                completed += 1;
                if completed % 100 == 0 || completed == total {
                    manifest.last_completed = highest_contiguous_done_with(
                        output_dir,
                        cfg.start_block,
                        cfg.end_block,
                        cfg.codes_only,
                        cfg.txs_only,
                        cfg.skip_raw_txs,
                    );
                    manifest.save_atomic(&manifest_path)?;
                    info!(
                        block,
                        completed,
                        total,
                        status = ?status,
                        "checkpoint"
                    );
                }
            }
            Err(err) => {
                permanent_failures += 1;
                consecutive_failures += 1;
                writeln!(errors_file, "{block}\t{err:?}")?;
                errors_file.flush()?;
                warn!(block, ?err, "block permanently failed");
                if consecutive_failures >= cfg.consecutive_failure_abort {
                    warn!(
                        consecutive_failures,
                        "aborting due to consecutive permanent failures"
                    );
                    break;
                }
            }
        }
    }

    manifest.last_completed = highest_contiguous_done_with(
        output_dir,
        cfg.start_block,
        cfg.end_block,
        cfg.codes_only,
        cfg.txs_only,
        cfg.skip_raw_txs,
    );
    manifest.save_atomic(&manifest_path)?;
    info!(completed, permanent_failures, "orchestrator done");

    Ok(OrchestratorReport {
        completed,
        permanent_failures,
    })
}

#[derive(Clone, Copy, Debug)]
enum ProcessStatus {
    Skipped,
    Wrote,
}

async fn process_block_with_retry(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
    cfg: &OrchestratorConfig,
    backfill: Option<Arc<BytecodeBackfill>>,
) -> Result<ProcessStatus, ExtractError> {
    let mut last_err: Option<ExtractError> = None;
    for attempt in 0..=cfg.max_retries {
        match process_block(client, output_dir, block, cfg, backfill.as_deref()).await {
            Ok(status) => return Ok(status),
            Err(ExtractError::Rpc(RpcError::RateLimited)) => {
                if attempt == cfg.max_retries {
                    return Err(last_err.unwrap_or(ExtractError::Rpc(RpcError::RateLimited)));
                }
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
            Err(err) => {
                if attempt == cfg.max_retries {
                    return Err(err);
                }
                last_err = Some(err);
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
        }
    }
    unreachable!("retry loop always returns")
}

async fn process_block_codes_only_with_retry(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
    cfg: &OrchestratorConfig,
    backfill: Option<Arc<BytecodeBackfill>>,
) -> Result<ProcessStatus, ExtractError> {
    let mut last_err: Option<ExtractError> = None;
    for attempt in 0..=cfg.max_retries {
        match process_block_codes_only(client, output_dir, block, backfill.as_deref()).await {
            Ok(status) => return Ok(status),
            Err(ExtractError::Rpc(RpcError::RateLimited)) => {
                if attempt == cfg.max_retries {
                    return Err(last_err.unwrap_or(ExtractError::Rpc(RpcError::RateLimited)));
                }
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
            Err(err) => {
                if attempt == cfg.max_retries {
                    return Err(err);
                }
                last_err = Some(err);
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
        }
    }
    unreachable!("retry loop always returns")
}

async fn process_block_codes_only(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
    backfill: Option<&BytecodeBackfill>,
) -> Result<ProcessStatus, ExtractError> {
    if block_bin_path(output_dir, Kind::States, block).exists() {
        return Ok(ProcessStatus::Skipped);
    }
    let traces = client.debug_trace_block(block).await?;
    let snapshot = frames_to_codes_only(block, traces, backfill)?;
    write_cache_snapshot(output_dir, &snapshot)?;
    Ok(ProcessStatus::Wrote)
}

async fn process_block_txs_only_with_retry(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
    cfg: &OrchestratorConfig,
) -> Result<ProcessStatus, ExtractError> {
    let mut last_err: Option<ExtractError> = None;
    for attempt in 0..=cfg.max_retries {
        match process_block_txs_only(client, output_dir, block).await {
            Ok(status) => return Ok(status),
            Err(ExtractError::Rpc(RpcError::RateLimited)) => {
                if attempt == cfg.max_retries {
                    return Err(last_err.unwrap_or(ExtractError::Rpc(RpcError::RateLimited)));
                }
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
            Err(err) => {
                if attempt == cfg.max_retries {
                    return Err(err);
                }
                last_err = Some(err);
                sleep_backoff(cfg.backoff_base_ms, attempt).await;
            }
        }
    }
    unreachable!("retry loop always returns")
}

async fn process_block_txs_only(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
) -> Result<ProcessStatus, ExtractError> {
    if block_bin_path(output_dir, Kind::Txs, block).exists() {
        return Ok(ProcessStatus::Skipped);
    }
    let fetched = client.get_block(block).await?;
    if fetched.block.block_number != block {
        return Err(ExtractError::Validation(format!(
            "block number mismatch for {block}: txs={}",
            fetched.block.block_number,
        )));
    }
    write_block_bin(output_dir, &fetched.block)?;
    Ok(ProcessStatus::Wrote)
}

async fn sleep_backoff(base_ms: u64, attempt: u32) {
    let factor = 1u64 << attempt.min(16);
    tokio::time::sleep(std::time::Duration::from_millis(
        base_ms.saturating_mul(factor),
    ))
    .await;
}

async fn process_block(
    client: &RpcClient,
    output_dir: &Path,
    block: u64,
    cfg: &OrchestratorConfig,
    backfill: Option<&BytecodeBackfill>,
) -> Result<ProcessStatus, ExtractError> {
    if block_files_exist_with(output_dir, block, cfg.skip_raw_txs) {
        return Ok(ProcessStatus::Skipped);
    }

    let fetched = client.get_block(block).await?;
    if fetched.block.block_number != block || fetched.header.block_number != block {
        return Err(ExtractError::Validation(format!(
            "block number mismatch for {block}: txs={} header={}",
            fetched.block.block_number, fetched.header.block_number
        )));
    }

    let block_json_path = output_dir.join("blocks_json").join(format!("{block}.json"));
    let bytes = serde_json::to_vec(&fetched.raw_json)
        .map_err(|e| ExtractError::Validation(format!("serialize block json: {e}")))?;
    atomic_write_bytes(&block_json_path, &bytes, "json.tmp")?;

    let traces = client.debug_trace_block(block).await?;
    if traces.len() != fetched.block.txs.len() {
        if client.chain().allow_trace_tx_count_mismatch() && traces.len() >= fetched.block.txs.len()
        {
            // BSC Parlia may apply validator-related state transitions at block boundaries.
            // The block transaction list does not include a synthetic Parlia system tx, so we
            // log the mismatch and keep the canonical JSON-RPC tx list unchanged.
            let extra_trace_count = traces.len() - fetched.block.txs.len();
            warn!(
                block,
                trace_count = traces.len(),
                tx_count = fetched.block.txs.len(),
                extra_trace_count,
                "trace tx count differs from block tx count"
            );
        } else {
            return Err(ExtractError::Validation(format!(
                "prestate tx count {} != block tx count {}",
                traces.len(),
                fetched.block.txs.len()
            )));
        }
    }
    let snapshot = frames_to_snapshot(block, traces, backfill)?;

    write_block_bin(output_dir, &fetched.block)?;
    write_header_bin(output_dir, &fetched.header)?;
    write_cache_snapshot_with_format(output_dir, &snapshot, cfg.state_format)?;
    if let Some(authorizations) = fetched.authorizations.as_ref() {
        write_authorizations_bin(output_dir, authorizations)?;
    }
    if !cfg.skip_raw_txs {
        let raw_txs = client.get_raw_txs(block, &fetched.raw_tx_hashes).await?;
        write_raw_txs_bin(output_dir, &raw_txs)?;
    }
    Ok(ProcessStatus::Wrote)
}

fn create_output_dirs(output_dir: &Path, codes_only: bool, txs_only: bool) -> std::io::Result<()> {
    let dirs: &[&str] = if codes_only {
        &["states"]
    } else if txs_only {
        &["txs"]
    } else {
        &[
            "states",
            "txs",
            "headers",
            "raw_txs",
            "authorizations",
            "blocks_json",
        ]
    };
    for dir in dirs {
        std::fs::create_dir_all(output_dir.join(dir))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Kind {
    States,
    Txs,
    Headers,
    RawTxs,
    Authorizations,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Kind::States => "states",
            Kind::Txs => "txs",
            Kind::Headers => "headers",
            Kind::RawTxs => "raw_txs",
            Kind::Authorizations => "authorizations",
        }
    }
}

fn block_bin_path(output_dir: &Path, kind: Kind, block: u64) -> PathBuf {
    output_dir.join(kind.dir()).join(format!("{block}.bin"))
}

fn block_json_path(output_dir: &Path, block: u64) -> PathBuf {
    output_dir.join("blocks_json").join(format!("{block}.json"))
}

#[cfg(test)]
fn block_files_exist(output_dir: &Path, block: u64) -> bool {
    block_files_exist_with(output_dir, block, false)
}

fn block_files_exist_with(output_dir: &Path, block: u64, skip_raw_txs: bool) -> bool {
    for kind in [Kind::States, Kind::Txs, Kind::Headers] {
        if !block_bin_path(output_dir, kind, block).exists() {
            return false;
        }
    }
    if !skip_raw_txs && !block_bin_path(output_dir, Kind::RawTxs, block).exists() {
        return false;
    }
    if !block_json_path(output_dir, block).exists() {
        return false;
    }

    match block_contains_type4_tx(output_dir, block) {
        Some(true) => block_bin_path(output_dir, Kind::Authorizations, block).exists(),
        Some(false) => true,
        None => false,
    }
}

fn block_contains_type4_tx(output_dir: &Path, block: u64) -> Option<bool> {
    let data = std::fs::read(block_bin_path(output_dir, Kind::Txs, block)).ok()?;
    let block_bin: BlockBin = bincode::deserialize(&data).ok()?;
    Some(block_bin.txs.iter().any(|tx| tx.tx_type == 4))
}

fn highest_contiguous_done_with(
    output_dir: &Path,
    start: u64,
    end: u64,
    codes_only: bool,
    txs_only: bool,
    skip_raw_txs: bool,
) -> Option<u64> {
    let mut last = None;
    for block in start..=end {
        let done = if codes_only {
            block_bin_path(output_dir, Kind::States, block).exists()
        } else if txs_only {
            block_bin_path(output_dir, Kind::Txs, block).exists()
        } else {
            block_files_exist_with(output_dir, block, skip_raw_txs)
        };
        if done {
            last = Some(block);
        } else {
            break;
        }
    }
    last
}

fn write_cache_snapshot(output_dir: &Path, snapshot: &CacheSnapshotRaw) -> std::io::Result<()> {
    write_cache_snapshot_with_format(output_dir, snapshot, StateFormat::AuthdbEvmBench)
}

fn write_cache_snapshot_with_format(
    output_dir: &Path,
    snapshot: &CacheSnapshotRaw,
    state_format: StateFormat,
) -> std::io::Result<()> {
    let path = block_bin_path(output_dir, Kind::States, snapshot.block_number);
    match state_format {
        StateFormat::RevmOctopusV86 => atomic_write_bincode(&path, snapshot),
        StateFormat::AuthdbEvmBench => {
            let converted = AuthdbCacheSnapshotOnDisk::from_raw(snapshot);
            atomic_write_bincode(&path, &converted)
        }
    }
}

fn write_block_bin(output_dir: &Path, block: &BlockBin) -> std::io::Result<()> {
    atomic_write_bincode(
        &block_bin_path(output_dir, Kind::Txs, block.block_number),
        block,
    )
}

fn write_header_bin(output_dir: &Path, header: &BlockHeaderBin) -> std::io::Result<()> {
    atomic_write_bincode(
        &block_bin_path(output_dir, Kind::Headers, header.block_number),
        header,
    )
}

fn write_raw_txs_bin(output_dir: &Path, raw_txs: &RawTxsBin) -> std::io::Result<()> {
    atomic_write_bincode(
        &block_bin_path(output_dir, Kind::RawTxs, raw_txs.block_number),
        raw_txs,
    )
}

fn write_authorizations_bin(
    output_dir: &Path,
    authorizations: &BlockAuthorizationsBin,
) -> std::io::Result<()> {
    atomic_write_bincode(
        &block_bin_path(
            output_dir,
            Kind::Authorizations,
            authorizations.block_number,
        ),
        authorizations,
    )
}

fn atomic_write_bincode<T: serde::Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = bincode::serialize(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    atomic_write_bytes(path, &bytes, "bin.tmp")
}

fn atomic_write_bytes(path: &Path, bytes: &[u8], tmp_ext: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(tmp_ext);
    {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn unix_timestamp_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

fn git_commit_hash() -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", env!("CARGO_MANIFEST_DIR"), "rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::TxBin;
    use tempfile::tempdir;

    #[test]
    fn block_files_exist_requires_core_files_and_block_json() {
        let dir = tempdir().unwrap();
        assert!(!block_files_exist(dir.path(), 1));

        write_cache_snapshot(
            dir.path(),
            &CacheSnapshotRaw {
                block_number: 1,
                has_state_clear: true,
                accounts: Default::default(),
                codes: Default::default(),
            },
        )
        .unwrap();
        assert!(!block_files_exist(dir.path(), 1));

        write_block_bin(
            dir.path(),
            &BlockBin {
                block_number: 1,
                txs: Vec::new(),
            },
        )
        .unwrap();
        write_header_bin(
            dir.path(),
            &BlockHeaderBin {
                block_number: 1,
                beneficiary: [0; 20],
                base_fee_per_gas: 0,
                timestamp: 0,
                gas_limit: 0,
                prevrandao: [0; 32],
            },
        )
        .unwrap();
        write_raw_txs_bin(
            dir.path(),
            &RawTxsBin {
                block_number: 1,
                enveloped: Vec::new(),
            },
        )
        .unwrap();
        assert!(!block_files_exist(dir.path(), 1));

        atomic_write_bytes(&block_json_path(dir.path(), 1), b"{}", "json.tmp").unwrap();
        assert!(block_files_exist(dir.path(), 1));
    }

    #[test]
    fn block_files_exist_can_skip_raw_txs() {
        let dir = tempdir().unwrap();
        write_cache_snapshot(
            dir.path(),
            &CacheSnapshotRaw {
                block_number: 1,
                has_state_clear: true,
                accounts: Default::default(),
                codes: Default::default(),
            },
        )
        .unwrap();
        write_block_bin(
            dir.path(),
            &BlockBin {
                block_number: 1,
                txs: Vec::new(),
            },
        )
        .unwrap();
        write_header_bin(
            dir.path(),
            &BlockHeaderBin {
                block_number: 1,
                beneficiary: [0; 20],
                base_fee_per_gas: 0,
                timestamp: 0,
                gas_limit: 0,
                prevrandao: [0; 32],
            },
        )
        .unwrap();
        atomic_write_bytes(&block_json_path(dir.path(), 1), b"{}", "json.tmp").unwrap();

        assert!(!block_files_exist(dir.path(), 1));
        assert!(block_files_exist_with(dir.path(), 1, true));
    }

    #[test]
    fn highest_contiguous_done_txs_only_requires_only_tx_bins() {
        let dir = tempdir().unwrap();
        write_block_bin(
            dir.path(),
            &BlockBin {
                block_number: 1,
                txs: Vec::new(),
            },
        )
        .unwrap();
        write_block_bin(
            dir.path(),
            &BlockBin {
                block_number: 2,
                txs: Vec::new(),
            },
        )
        .unwrap();

        assert_eq!(
            highest_contiguous_done_with(dir.path(), 1, 3, false, true, false),
            Some(2)
        );
    }

    #[test]
    fn block_files_exist_requires_authorizations_for_type4_blocks() {
        let dir = tempdir().unwrap();
        write_cache_snapshot(
            dir.path(),
            &CacheSnapshotRaw {
                block_number: 1,
                has_state_clear: true,
                accounts: Default::default(),
                codes: Default::default(),
            },
        )
        .unwrap();
        write_block_bin(
            dir.path(),
            &BlockBin {
                block_number: 1,
                txs: vec![tx_bin_with_type(4)],
            },
        )
        .unwrap();
        write_header_bin(
            dir.path(),
            &BlockHeaderBin {
                block_number: 1,
                beneficiary: [0; 20],
                base_fee_per_gas: 0,
                timestamp: 0,
                gas_limit: 0,
                prevrandao: [0; 32],
            },
        )
        .unwrap();
        write_raw_txs_bin(
            dir.path(),
            &RawTxsBin {
                block_number: 1,
                enveloped: vec![Some(vec![0x04])],
            },
        )
        .unwrap();
        atomic_write_bytes(&block_json_path(dir.path(), 1), b"{}", "json.tmp").unwrap();

        assert!(!block_files_exist(dir.path(), 1));

        write_authorizations_bin(
            dir.path(),
            &BlockAuthorizationsBin {
                block_number: 1,
                tx_authorizations: vec![],
            },
        )
        .unwrap();
        assert!(block_files_exist(dir.path(), 1));
    }

    fn tx_bin_with_type(tx_type: u8) -> TxBin {
        TxBin {
            tx_type,
            caller: [0; 20],
            gas_limit: 0,
            gas_price: 0,
            to: None,
            value: [0; 32],
            data: Vec::new(),
            nonce: 0,
            chain_id: None,
            access_list: Vec::new(),
            gas_priority_fee: None,
            max_fee_per_blob_gas: 0,
            source_hash: None,
            mint: None,
            is_system_tx: false,
        }
    }
}
