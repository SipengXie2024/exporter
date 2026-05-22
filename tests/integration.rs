use std::sync::Arc;

use exporter::block_hashes::write_block_hashes_bin;
use exporter::chains::ChainKind;
use exporter::orchestrator::{run_orchestrator, OrchestratorConfig};
use exporter::rpc::{parse_u64_hex, RpcClient};
use exporter::schema::StateFormat;

#[tokio::test]
#[ignore]
async fn live_smoke_base_5_blocks() {
    run_fixed_smoke(ChainKind::Base, 38_004_930).await;
}

#[tokio::test]
#[ignore]
async fn live_smoke_ethereum_5_blocks() {
    run_fixed_smoke(ChainKind::Ethereum, 22_000_000).await;
}

#[tokio::test]
#[ignore]
async fn live_smoke_bsc_5_recent_blocks() {
    let chain = ChainKind::Bsc.build();
    let client = Arc::new(RpcClient::new(chain.default_rpc_url().unwrap(), chain));
    let latest_hex: String = client
        .call("eth_blockNumber", serde_json::json!([]))
        .await
        .unwrap();
    let latest = parse_u64_hex(&latest_hex).unwrap();
    run_smoke_with_client(client, latest.saturating_sub(300), 5).await;
}

async fn run_fixed_smoke(kind: ChainKind, start: u64) {
    let chain = kind.build();
    let client = Arc::new(RpcClient::new(chain.default_rpc_url().unwrap(), chain));
    run_smoke_with_client(client, start, 5).await;
}

async fn run_smoke_with_client(client: Arc<RpcClient>, start: u64, count: u64) {
    let dir = tempfile::tempdir().unwrap();
    let end = start + count - 1;
    let cfg = OrchestratorConfig {
        start_block: start,
        end_block: end,
        threads: 2,
        max_retries: 5,
        backoff_base_ms: 250,
        consecutive_failure_abort: 2,
        codes_only: false,
        txs_only: false,
        skip_raw_txs: false,
        state_format: StateFormat::AuthdbEvmBench,
    };
    let report = run_orchestrator(client.clone(), dir.path(), cfg, None)
        .await
        .unwrap();
    assert_eq!(report.permanent_failures, 0);
    assert_eq!(report.completed, count as usize);
    let hashes = write_block_hashes_bin(&client, dir.path(), start, end)
        .await
        .unwrap();
    assert_eq!(hashes as u64, count + 256);

    for block in start..=end {
        for subdir in ["states", "txs", "headers", "raw_txs"] {
            assert!(
                dir.path()
                    .join(subdir)
                    .join(format!("{block}.bin"))
                    .is_file(),
                "missing {subdir}/{block}.bin"
            );
        }
        assert!(
            dir.path()
                .join("blocks_json")
                .join(format!("{block}.json"))
                .is_file(),
            "missing blocks_json/{block}.json"
        );
    }
}
