use revm::bytecode::JumpTable;
use revm::primitives::{Address, Bytes, HashMap, B256, U256};
use revm::state::{AccountInfo, Bytecode};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BytecodeV86 {
    Eip7702 {
        delegated_address: Address,
        version: u8,
        raw: Bytes,
    },
    LegacyAnalyzed {
        bytecode: Bytes,
        original_len: usize,
        jump_table: JumpTable,
    },
}

impl From<BytecodeV86> for Bytecode {
    fn from(v: BytecodeV86) -> Self {
        match v {
            BytecodeV86::LegacyAnalyzed {
                bytecode,
                original_len,
                jump_table,
            } => Bytecode::new_analyzed(bytecode, original_len, jump_table),
            BytecodeV86::Eip7702 { raw, .. } => {
                Bytecode::new_eip7702_raw(raw).expect("stored EIP-7702 bytecode must be valid")
            }
        }
    }
}

impl From<Bytecode> for BytecodeV86 {
    fn from(bytecode: Bytecode) -> Self {
        if let Some(delegated_address) = bytecode.eip7702_address() {
            let raw = bytecode.original_bytes();
            let version = raw.get(2).copied().unwrap_or(0);
            BytecodeV86::Eip7702 {
                delegated_address,
                version,
                raw,
            }
        } else {
            BytecodeV86::LegacyAnalyzed {
                bytecode: bytecode.bytecode().clone(),
                original_len: bytecode.len(),
                jump_table: bytecode
                    .legacy_jump_table()
                    .expect("legacy bytecode must have a jump table")
                    .clone(),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub info: Option<AccountInfo>,
    pub storage: HashMap<U256, U256>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheSnapshotRaw {
    pub block_number: u64,
    pub has_state_clear: bool,
    pub accounts: HashMap<Address, AccountSnapshot>,
    pub codes: HashMap<B256, BytecodeV86>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockBin {
    pub block_number: u64,
    pub txs: Vec<TxBin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxBin {
    pub tx_type: u8,
    pub caller: [u8; 20],
    pub gas_limit: u64,
    pub gas_price: u128,
    pub to: Option<[u8; 20]>,
    pub value: [u8; 32],
    pub data: Vec<u8>,
    pub nonce: u64,
    pub chain_id: Option<u64>,
    pub access_list: Vec<AccessListItemBin>,
    pub gas_priority_fee: Option<u128>,
    pub max_fee_per_blob_gas: u128,
    pub source_hash: Option<[u8; 32]>,
    pub mint: Option<[u8; 32]>,
    pub is_system_tx: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessListItemBin {
    pub address: [u8; 20],
    pub storage_keys: Vec<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockHeaderBin {
    pub block_number: u64,
    pub beneficiary: [u8; 20],
    pub base_fee_per_gas: u128,
    pub timestamp: u64,
    pub gas_limit: u64,
    pub prevrandao: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTxsBin {
    pub block_number: u64,
    pub enveloped: Vec<Option<Vec<u8>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockAuthorizationsBin {
    pub block_number: u64,
    pub tx_authorizations: Vec<(usize, Vec<AuthorizationBin>)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationBin {
    pub chain_id: u64,
    pub address: [u8; 20],
    pub nonce: u64,
    pub y_parity: u8,
    pub r: [u8; 32],
    pub s: [u8; 32],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_roundtrip_base_38004930() {
        let bytes = std::fs::read("/home/ubuntu/sipeng/bench_data_base/states/38004930.bin").unwrap();
        let snap1: CacheSnapshotRaw = bincode::deserialize(&bytes).unwrap();
        let reencoded = bincode::serialize(&snap1).unwrap();
        let snap2: CacheSnapshotRaw = bincode::deserialize(&reencoded).unwrap();

        assert_eq!(snap1.block_number, snap2.block_number);
        assert_eq!(snap1.has_state_clear, snap2.has_state_clear);
        assert_eq!(snap1.accounts.len(), snap2.accounts.len());
        assert_eq!(snap1.codes.len(), snap2.codes.len());

        for (addr, acc1) in &snap1.accounts {
            let acc2 = snap2.accounts.get(addr).unwrap();
            assert_eq!(acc1.info, acc2.info);
            assert_eq!(acc1.storage, acc2.storage);
        }

        for (hash, code1) in &snap1.codes {
            let code2 = snap2.codes.get(hash).unwrap();
            let b1: Bytecode = code1.clone().into();
            let b2: Bytecode = code2.clone().into();
            assert_eq!(b1.original_bytes(), b2.original_bytes());
        }
    }
}
