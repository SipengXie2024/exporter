use clap::ValueEnum;
use std::sync::Arc;
use thiserror::Error;

use crate::rpc::{hex_to_fixed_array, RpcError};

pub mod arbitrum;
pub mod base;
pub mod bsc;
pub mod ethereum;

pub trait Chain: Send + Sync {
    fn name(&self) -> &'static str;
    fn chain_id(&self) -> u64;
    fn default_rpc_url(&self) -> Result<String, ChainConfigError>;

    /// Optional separate endpoint for `eth_getRawTransactionByHash`. Returning `None`
    /// reuses `default_rpc_url`. Useful when the trace-supporting endpoint blocks raw-tx
    /// fetches (e.g., bsc.drpc.org free tier) and a different endpoint serves them.
    fn default_raw_tx_rpc_url(&self) -> Option<String> {
        None
    }

    fn is_deposit_tx(&self, _tx_type: u8) -> bool {
        false
    }

    fn allow_trace_tx_count_mismatch(&self) -> bool {
        false
    }

    fn raw_tx_batch_size(&self) -> usize {
        50
    }

    fn block_hash_batch_size(&self) -> usize {
        100
    }

    fn block_hash_batch_pause_ms(&self) -> u64 {
        0
    }

    fn prevrandao(
        &self,
        mix_hash: Option<&str>,
        difficulty: Option<&str>,
    ) -> Result<[u8; 32], RpcError> {
        let value = mix_hash
            .or(difficulty)
            .ok_or_else(|| RpcError::Parse("missing mixHash/prevrandao".into()))?;
        hex_to_fixed_array::<32>(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ChainKind {
    Ethereum,
    Base,
    #[value(alias = "arb")]
    Arbitrum,
    Bsc,
}

impl ChainKind {
    pub fn build(self) -> Arc<dyn Chain> {
        match self {
            ChainKind::Ethereum => Arc::new(ethereum::Ethereum),
            ChainKind::Base => Arc::new(base::Base),
            ChainKind::Arbitrum => Arc::new(arbitrum::Arbitrum),
            ChainKind::Bsc => Arc::new(bsc::Bsc),
        }
    }
}

#[derive(Debug, Error)]
pub enum ChainConfigError {
    #[error("missing RPC endpoint for {chain}; pass --rpc-url or set {env_var}")]
    MissingRpcEnv {
        chain: &'static str,
        env_var: &'static str,
    },
}
