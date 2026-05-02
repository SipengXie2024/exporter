use crate::chains::{Chain, ChainConfigError};
use crate::rpc::{hex_to_fixed_array, RpcError};

pub struct Base;

impl Chain for Base {
    fn name(&self) -> &'static str {
        "base"
    }

    fn chain_id(&self) -> u64 {
        8453
    }

    fn default_rpc_url(&self) -> Result<String, ChainConfigError> {
        std::env::var("ALCHEMY_BASE_MAINNET_RPC_URL").map_err(|_| ChainConfigError::MissingRpcEnv {
            chain: self.name(),
            env_var: "ALCHEMY_BASE_MAINNET_RPC_URL",
        })
    }

    fn is_deposit_tx(&self, tx_type: u8) -> bool {
        tx_type == 0x7e
    }

    fn raw_tx_batch_size(&self) -> usize {
        500
    }

    fn prevrandao(
        &self,
        mix_hash: Option<&str>,
        _difficulty: Option<&str>,
    ) -> Result<[u8; 32], RpcError> {
        let value = mix_hash.ok_or_else(|| RpcError::Parse("missing mixHash".into()))?;
        hex_to_fixed_array::<32>(value)
    }
}
