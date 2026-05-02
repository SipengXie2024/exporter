use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use revm::primitives::{Bytes, HashMap, B256};
use revm::state::Bytecode;
use serde::Deserialize;
use thiserror::Error;

use crate::rpc::hex_to_b256;
use crate::schema::BytecodeV86;

pub type BytecodeBackfill = HashMap<B256, BytecodeV86>;

#[derive(Debug, Deserialize)]
struct BytecodeBackfillEntry {
    hash: String,
    bytecode: String,
}

#[derive(Debug, Error)]
pub enum BackfillError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("parse: {0}")]
    Parse(String),
    #[error("entry {index} hash mismatch: declared={declared}, computed={computed}")]
    HashMismatch {
        index: usize,
        declared: B256,
        computed: B256,
    },
}

pub fn load_bytecode_backfill(path: &Path) -> Result<BytecodeBackfill, BackfillError> {
    let file = File::open(path)?;
    let entries: Vec<BytecodeBackfillEntry> = serde_json::from_reader(BufReader::new(file))?;
    let mut out = HashMap::default();

    for (index, entry) in entries.into_iter().enumerate() {
        let declared = hex_to_b256(&entry.hash).map_err(|e| BackfillError::Parse(e.to_string()))?;
        let raw = parse_prefixed_even_hex(&entry.bytecode)
            .map_err(|e| BackfillError::Parse(format!("entry {index} bytecode: {e}")))?;
        let bytecode = Bytecode::new_raw_checked(Bytes::from(raw))
            .map_err(|e| BackfillError::Parse(format!("entry {index} bytecode: {e}")))?;
        let computed = bytecode.hash_slow();
        if computed != declared {
            return Err(BackfillError::HashMismatch {
                index,
                declared,
                computed,
            });
        }
        out.entry(declared)
            .or_insert_with(|| BytecodeV86::from(bytecode));
    }

    Ok(out)
}

fn parse_prefixed_even_hex(value: &str) -> Result<Vec<u8>, String> {
    let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    else {
        return Err("expected 0x-prefixed hex".into());
    };
    if hex.len() % 2 != 0 {
        return Err("hex string must have an even number of digits".into());
    }
    hex::decode(hex).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_odd_hex() {
        assert!(parse_prefixed_even_hex("0xabc").is_err());
    }
}
