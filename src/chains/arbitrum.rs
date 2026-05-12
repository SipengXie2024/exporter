use crate::chains::{Chain, ChainConfigError};
use crate::rpc::{hex_to_fixed_array, RpcError};

pub struct Arbitrum;

impl Chain for Arbitrum {
    fn name(&self) -> &'static str {
        "arbitrum"
    }

    fn chain_id(&self) -> u64 {
        42161
    }

    fn default_rpc_url(&self) -> Result<String, ChainConfigError> {
        if let Ok(url) = std::env::var("ALCHEMY_URL") {
            return Ok(url);
        }
        if let Ok(key) = std::env::var("ALCHEMY_API_KEY") {
            return Ok(format!("https://arb-mainnet.g.alchemy.com/v2/{key}"));
        }
        Err(ChainConfigError::MissingRpcEnv {
            chain: self.name(),
            env_var: "ALCHEMY_URL or ALCHEMY_API_KEY",
        })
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
