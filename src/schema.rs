use revm::bytecode::JumpTable;
use revm::primitives::{Address, Bytes, HashMap, B256, U256};
use revm::state::{AccountInfo, Bytecode};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StateFormat {
    RevmOctopusV86,
    AuthdbEvmBench,
}

impl StateFormat {
    pub fn default_manifest_value() -> Self {
        StateFormat::AuthdbEvmBench
    }
}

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
pub struct AuthdbAccountInfo {
    pub balance: [u8; 32],
    pub nonce: u64,
    pub code_hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthdbAccountSnapshotOnDisk {
    pub info: Option<AuthdbAccountInfo>,
    pub storage: Vec<([u8; 32], [u8; 32])>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthdbCacheSnapshotOnDisk {
    pub block_number: u64,
    pub has_state_clear: bool,
    pub accounts: Vec<([u8; 20], AuthdbAccountSnapshotOnDisk)>,
    pub codes: Vec<([u8; 32], Vec<u8>)>,
}

impl AuthdbCacheSnapshotOnDisk {
    pub fn from_raw(snapshot: &CacheSnapshotRaw) -> Self {
        let mut accounts: Vec<_> = snapshot
            .accounts
            .iter()
            .map(|(addr, acct)| {
                let mut storage: Vec<_> = acct
                    .storage
                    .iter()
                    .map(|(slot, value)| (slot.to_be_bytes(), value.to_be_bytes()))
                    .collect();
                storage.sort_by_key(|(slot, _)| *slot);

                (
                    addr.0 .0,
                    AuthdbAccountSnapshotOnDisk {
                        info: acct.info.as_ref().map(|info| AuthdbAccountInfo {
                            balance: info.balance.to_be_bytes(),
                            nonce: info.nonce,
                            code_hash: info.code_hash.0,
                        }),
                        storage,
                    },
                )
            })
            .collect();
        accounts.sort_by_key(|(addr, _)| *addr);

        let mut codes: Vec<([u8; 32], Vec<u8>)> = snapshot
            .codes
            .iter()
            .map(|(hash, bytecode)| (hash.0, bytecode_raw_bytes(bytecode)))
            .collect();
        for acct in snapshot.accounts.values() {
            let Some(info) = &acct.info else {
                continue;
            };
            let Some(code) = &info.code else {
                continue;
            };
            let hash = info.code_hash.0;
            if !codes.iter().any(|(existing, _)| existing == &hash) {
                codes.push((hash, code.original_bytes().to_vec()));
            }
        }
        codes.sort_by_key(|(hash, _)| *hash);

        Self {
            block_number: snapshot.block_number,
            has_state_clear: snapshot.has_state_clear,
            accounts,
            codes,
        }
    }
}

fn bytecode_raw_bytes(bytecode: &BytecodeV86) -> Vec<u8> {
    match bytecode {
        BytecodeV86::Eip7702 { raw, .. } => raw.to_vec(),
        BytecodeV86::LegacyAnalyzed {
            bytecode,
            original_len,
            ..
        } => bytecode
            .get(..*original_len)
            .unwrap_or(bytecode.as_ref())
            .to_vec(),
    }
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
    fn authdb_snapshot_conversion_uses_vec_raw_bytecode_schema() {
        let addr = Address::from([0x11; 20]);
        let slot = U256::from(7);
        let value = U256::from(9);
        let raw_code = Bytes::from_static(&[0x60, 0x00]);
        let bytecode = Bytecode::new_legacy(raw_code.clone());
        let code_hash = bytecode.hash_slow();

        let mut accounts = HashMap::default();
        let mut storage = HashMap::default();
        storage.insert(slot, value);
        accounts.insert(
            addr,
            AccountSnapshot {
                info: Some(AccountInfo {
                    balance: U256::from(5),
                    nonce: 3,
                    code_hash,
                    code: None,
                    ..AccountInfo::default()
                }),
                storage,
            },
        );

        let mut codes = HashMap::default();
        codes.insert(code_hash, BytecodeV86::from(bytecode));

        let raw = CacheSnapshotRaw {
            block_number: 42,
            has_state_clear: true,
            accounts,
            codes,
        };
        let converted = AuthdbCacheSnapshotOnDisk::from_raw(&raw);
        let decoded: AuthdbCacheSnapshotOnDisk =
            bincode::deserialize(&bincode::serialize(&converted).unwrap()).unwrap();

        assert_eq!(decoded.block_number, 42);
        assert_eq!(decoded.accounts[0].0, [0x11; 20]);
        assert_eq!(decoded.accounts[0].1.info.as_ref().unwrap().nonce, 3);
        assert_eq!(
            decoded.accounts[0].1.storage[0],
            (slot.to_be_bytes(), value.to_be_bytes())
        );
        assert_eq!(decoded.codes, vec![(code_hash.0, raw_code.to_vec())]);
    }

    #[test]
    fn authdb_snapshot_conversion_includes_inline_account_code() {
        let bytecode = Bytecode::new_raw_checked(Bytes::from_static(&[0x60, 0x01])).unwrap();
        let code_hash = bytecode.hash_slow();

        let mut accounts = HashMap::default();
        accounts.insert(
            Address::from([0x22; 20]),
            AccountSnapshot {
                info: Some(AccountInfo {
                    code_hash,
                    code: Some(bytecode),
                    ..AccountInfo::default()
                }),
                storage: HashMap::default(),
            },
        );

        let raw = CacheSnapshotRaw {
            block_number: 1,
            has_state_clear: true,
            accounts,
            codes: HashMap::default(),
        };

        let converted = AuthdbCacheSnapshotOnDisk::from_raw(&raw);
        assert_eq!(converted.codes, vec![(code_hash.0, vec![0x60, 0x01])]);
    }

    #[test]
    fn schema_roundtrip_base_38004930() {
        let bytes =
            std::fs::read("/home/ubuntu/sipeng/bench_data_base/states/38004930.bin").unwrap();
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
