use crate::chains::{Chain, ChainConfigError};
use crate::rpc::{hex_to_fixed_array, RpcError};

pub struct Ethereum;

impl Chain for Ethereum {
    fn name(&self) -> &'static str {
        "ethereum"
    }

    fn chain_id(&self) -> u64 {
        1
    }

    fn default_rpc_url(&self) -> Result<String, ChainConfigError> {
        if let Ok(url) = std::env::var("ALCHEMY_URL") {
            return Ok(url);
        }
        if let Ok(key) = std::env::var("ALCHEMY_API_KEY") {
            return Ok(format!("https://eth-mainnet.g.alchemy.com/v2/{key}"));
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
