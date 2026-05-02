use crate::chains::{Chain, ChainConfigError};

pub struct Bsc;

impl Chain for Bsc {
    fn name(&self) -> &'static str {
        "bsc"
    }

    fn chain_id(&self) -> u64 {
        56
    }

    fn default_rpc_url(&self) -> Result<String, ChainConfigError> {
        // drpc free tier traces blocks (sliding archive window) but blocks
        // eth_getRawTransactionByHash. nodies.app handles raw_tx for any historical
        // tx hash since raw_tx is just stored RLP, not state-dependent.
        Ok("https://bsc.drpc.org".to_string())
    }

    fn default_raw_tx_rpc_url(&self) -> Option<String> {
        Some("https://bsc-pokt.nodies.app".to_string())
    }

    fn allow_trace_tx_count_mismatch(&self) -> bool {
        true
    }

    fn raw_tx_batch_size(&self) -> usize {
        25
    }

    fn block_hash_batch_size(&self) -> usize {
        3
    }

    fn block_hash_batch_pause_ms(&self) -> u64 {
        200
    }
}
