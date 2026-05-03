use revm::primitives::{keccak256, Address, Bytes, HashMap, B256, KECCAK_EMPTY, U256};
use revm::state::{AccountInfo, Bytecode};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::backfill::BytecodeBackfill;
use crate::rpc::{hex_to_bytes, hex_to_fixed_array, parse_u64_value, RpcError};
use crate::schema::{AccountSnapshot, BytecodeV86, CacheSnapshotRaw};

#[derive(Clone, Debug, Deserialize)]
pub struct TraceFrame {
    #[serde(default)]
    pub result: std::collections::HashMap<String, TraceAccount>,
    #[serde(default)]
    pub error: Option<TraceFrameError>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TraceFrameError {
    pub message: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TraceAccount {
    #[serde(default)]
    pub balance: Option<String>,
    #[serde(default)]
    pub nonce: Option<Value>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub storage: std::collections::HashMap<String, String>,
}

#[derive(Debug, Error)]
pub enum TraceError {
    #[error("trace frame error: {0}")]
    Frame(String),
    #[error("parse: {0}")]
    Parse(#[from] RpcError),
    #[error("bytecode hash collision for {0}")]
    CodeHashCollision(B256),
    #[error("invalid EIP-7702 delegated bytecode length: {0}")]
    InvalidEip7702Length(usize),
}

pub fn frames_to_codes_only(
    block_number: u64,
    frames: Vec<TraceFrame>,
    backfill: Option<&BytecodeBackfill>,
) -> Result<CacheSnapshotRaw, TraceError> {
    let mut codes: HashMap<B256, BytecodeV86> = HashMap::default();
    let mut seen_first_prestate: std::collections::HashSet<Address> =
        std::collections::HashSet::new();

    for frame in frames {
        if let Some(err) = frame.error {
            return Err(TraceError::Frame(err.message));
        }
        for (addr_str, acct) in frame.result {
            let addr = Address::from(hex_to_fixed_array::<20>(&addr_str)?);
            if !seen_first_prestate.insert(addr) {
                continue;
            }
            let raw_code = acct
                .code
                .as_deref()
                .map(hex_to_bytes)
                .transpose()?
                .unwrap_or_default();
            if raw_code.is_empty() {
                continue;
            }
            let code_hash = keccak256(&raw_code);
            let bytecode = bytecode_v86_from_raw(&raw_code)?;
            insert_code(&mut codes, code_hash, bytecode)?;
        }
    }

    let mut snapshot = CacheSnapshotRaw {
        block_number,
        has_state_clear: true,
        accounts: HashMap::default(),
        codes,
    };
    if let Some(backfill) = backfill {
        apply_backfill_to_snapshot(&mut snapshot, backfill)?;
    }
    Ok(snapshot)
}

pub fn frames_to_snapshot(
    block_number: u64,
    frames: Vec<TraceFrame>,
    backfill: Option<&BytecodeBackfill>,
) -> Result<CacheSnapshotRaw, TraceError> {
    let mut accounts: HashMap<Address, AccountSnapshot> = HashMap::default();
    let mut codes: HashMap<B256, BytecodeV86> = HashMap::default();

    for frame in frames {
        if let Some(err) = frame.error {
            return Err(TraceError::Frame(err.message));
        }
        for (addr_str, acct) in frame.result {
            let addr = Address::from(hex_to_fixed_array::<20>(&addr_str)?);
            let raw_code = acct
                .code
                .as_deref()
                .map(hex_to_bytes)
                .transpose()?
                .unwrap_or_default();
            let code_hash = if raw_code.is_empty() {
                KECCAK_EMPTY
            } else {
                keccak256(&raw_code)
            };
            let info = AccountInfo {
                balance: acct
                    .balance
                    .as_deref()
                    .map(hex_to_fixed_array::<32>)
                    .transpose()?
                    .map(U256::from_be_bytes)
                    .unwrap_or(U256::ZERO),
                nonce: acct
                    .nonce
                    .as_ref()
                    .map(parse_u64_value)
                    .transpose()?
                    .unwrap_or(0),
                code_hash,
                code: None,
                ..AccountInfo::default()
            };

            let entry = accounts.entry(addr).or_insert_with(|| AccountSnapshot {
                info: None,
                storage: HashMap::default(),
            });
            let is_first_account_prestate = entry.info.is_none();
            if is_first_account_prestate {
                entry.info = Some(info);
            }

            for (slot_str, value_str) in acct.storage {
                let slot = U256::from_be_bytes(hex_to_fixed_array::<32>(&slot_str)?);
                let value = U256::from_be_bytes(hex_to_fixed_array::<32>(&value_str)?);
                entry.storage.entry(slot).or_insert(value);
            }

            if is_first_account_prestate && !raw_code.is_empty() {
                let bytecode = bytecode_v86_from_raw(&raw_code)?;
                insert_code(&mut codes, code_hash, bytecode)?;
            }
        }
    }

    let mut snapshot = CacheSnapshotRaw {
        block_number,
        has_state_clear: true,
        accounts,
        codes,
    };
    if let Some(backfill) = backfill {
        apply_backfill_to_snapshot(&mut snapshot, backfill)?;
    }
    Ok(snapshot)
}

pub fn bytecode_v86_from_raw(raw: &[u8]) -> Result<BytecodeV86, TraceError> {
    if raw.starts_with(&[0xef, 0x01, 0x00]) && raw.len() == 23 {
        // prestateTracer exposes only raw code; an exact 23-byte legacy code with
        // this fingerprint is indistinguishable from an EIP-7702 designator.
        return Ok(BytecodeV86::Eip7702 {
            delegated_address: Address::from_slice(&raw[3..23]),
            version: 0,
            raw: Bytes::copy_from_slice(raw),
        });
    }

    Ok(BytecodeV86::from(Bytecode::new_legacy(
        Bytes::copy_from_slice(raw),
    )))
}

fn apply_backfill_to_snapshot(
    snapshot: &mut CacheSnapshotRaw,
    backfill: &BytecodeBackfill,
) -> Result<usize, TraceError> {
    let mut inserted = 0usize;
    for acct in snapshot.accounts.values() {
        let Some(info) = &acct.info else {
            continue;
        };
        if info.code_hash == KECCAK_EMPTY || snapshot.codes.contains_key(&info.code_hash) {
            continue;
        }
        if let Some(code) = backfill.get(&info.code_hash) {
            insert_code(&mut snapshot.codes, info.code_hash, code.clone())?;
            inserted += 1;
        }
    }
    Ok(inserted)
}

fn insert_code(
    codes: &mut HashMap<B256, BytecodeV86>,
    hash: B256,
    bytecode: BytecodeV86,
) -> Result<(), TraceError> {
    match codes.get(&hash) {
        None => {
            codes.insert(hash, bytecode);
            Ok(())
        }
        Some(existing) if existing == &bytecode => Ok(()),
        Some(_) => Err(TraceError::CodeHashCollision(hash)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_eip7702_magic() {
        let mut raw = vec![0xef, 0x01, 0x00];
        raw.extend([0x11; 20]);
        let code = bytecode_v86_from_raw(&raw).unwrap();
        match code {
            BytecodeV86::Eip7702 {
                delegated_address,
                version,
                raw: stored,
            } => {
                assert_eq!(delegated_address, Address::repeat_byte(0x11));
                assert_eq!(version, 0);
                assert_eq!(stored.as_ref(), raw.as_slice());
            }
            BytecodeV86::LegacyAnalyzed { .. } => panic!("expected EIP-7702"),
        }
    }

    #[test]
    fn eip7702_magic_requires_exact_delegation_length() {
        let mut raw_22 = vec![0xef, 0x01, 0x00];
        raw_22.extend([0x11; 19]);
        assert!(matches!(
            bytecode_v86_from_raw(&raw_22).unwrap(),
            BytecodeV86::LegacyAnalyzed { .. }
        ));

        let mut raw_24 = vec![0xef, 0x01, 0x00];
        raw_24.extend([0x11; 21]);
        assert!(matches!(
            bytecode_v86_from_raw(&raw_24).unwrap(),
            BytecodeV86::LegacyAnalyzed { .. }
        ));

        let mut non_magic = vec![0xef, 0x02, 0x00];
        non_magic.extend([0x11; 20]);
        assert!(matches!(
            bytecode_v86_from_raw(&non_magic).unwrap(),
            BytecodeV86::LegacyAnalyzed { .. }
        ));
    }

    #[test]
    fn first_prestate_wins_for_account_info() {
        let addr = "0x0000000000000000000000000000000000000001".to_string();
        let mut first = std::collections::HashMap::new();
        first.insert(
            addr.clone(),
            TraceAccount {
                balance: Some("0x01".into()),
                nonce: Some(Value::String("0x05".into())),
                code: None,
                storage: std::collections::HashMap::new(),
            },
        );
        let mut second = std::collections::HashMap::new();
        second.insert(
            addr.clone(),
            TraceAccount {
                balance: Some("0x02".into()),
                nonce: Some(Value::String("0x06".into())),
                code: None,
                storage: std::collections::HashMap::new(),
            },
        );
        let snap = frames_to_snapshot(
            1,
            vec![
                TraceFrame {
                    result: first,
                    error: None,
                },
                TraceFrame {
                    result: second,
                    error: None,
                },
            ],
            None,
        )
        .unwrap();
        let account = snap
            .accounts
            .get(&Address::from([
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
            ]))
            .unwrap();
        assert_eq!(account.info.as_ref().unwrap().nonce, 5);
    }
}
