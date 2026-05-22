use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::rpc::{hex_to_fixed_array, parse_u64_hex, RpcClient, RpcError};

pub const AUX_MAGIC_V2: u64 = 0x4255_4D41_0000_0002; // "BUMA" + v2

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncleInfo {
    pub miner: [u8; 20],
    pub depth: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockMetaAux {
    pub hash: [u8; 32],
    pub gas_used: u64,
    pub uncles: Vec<UncleInfo>,
}

#[derive(Serialize, Deserialize)]
struct BlockMetaAuxFile {
    magic: u64,
    entries: Vec<(u64, BlockMetaAux)>,
}

#[derive(Debug, Error)]
pub enum BlockMetaAuxError {
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("bincode: {0}")]
    Bincode(#[from] bincode::Error),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcBlockMeta {
    hash: String,
    gas_used: String,
    #[serde(default)]
    uncles: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcUncleHeader {
    miner: String,
    number: String,
}

pub async fn write_block_meta_aux_bin(
    client: &RpcClient,
    output_dir: &Path,
    start_block: u64,
    end_block: u64,
) -> Result<usize, BlockMetaAuxError> {
    let aux_start = start_block.saturating_sub(256);
    let mut entries = Vec::with_capacity((end_block - aux_start + 1) as usize);
    for block in aux_start..=end_block {
        entries.push((block, fetch_block_meta_aux(client, block).await?));
    }
    let bytes = serialize_file(&entries)?;
    atomic_write_bytes(&output_dir.join("block_meta_aux.bin"), &bytes)?;
    Ok(entries.len())
}

pub fn serialize_file(entries: &[(u64, BlockMetaAux)]) -> Result<Vec<u8>, bincode::Error> {
    let file = BlockMetaAuxFile {
        magic: AUX_MAGIC_V2,
        entries: entries.to_vec(),
    };
    bincode::serialize(&file)
}

async fn fetch_block_meta_aux(
    client: &RpcClient,
    block: u64,
) -> Result<BlockMetaAux, BlockMetaAuxError> {
    let block_hex = format!("0x{block:x}");
    let meta: RpcBlockMeta = client
        .call(
            "eth_getBlockByNumber",
            serde_json::json!([block_hex, false]),
        )
        .await?;
    let mut uncles = Vec::with_capacity(meta.uncles.len());
    for idx in 0..meta.uncles.len() {
        uncles.push(fetch_uncle_info(client, block, idx).await?);
    }
    Ok(BlockMetaAux {
        hash: hex_to_fixed_array::<32>(&meta.hash)?,
        gas_used: parse_u64_hex(&meta.gas_used)?,
        uncles,
    })
}

async fn fetch_uncle_info(
    client: &RpcClient,
    canonical_block: u64,
    index: usize,
) -> Result<UncleInfo, BlockMetaAuxError> {
    let block_hex = format!("0x{canonical_block:x}");
    let index_hex = format!("0x{index:x}");
    let uncle: RpcUncleHeader = client
        .call(
            "eth_getUncleByBlockNumberAndIndex",
            serde_json::json!([block_hex, index_hex]),
        )
        .await?;
    let uncle_block = parse_u64_hex(&uncle.number)?;
    let depth = canonical_block.saturating_sub(uncle_block);
    if !(1..=6).contains(&depth) {
        return Err(BlockMetaAuxError::Rpc(RpcError::Parse(format!(
            "uncle depth {depth} outside valid 1..=6 window for block {canonical_block}"
        ))));
    }
    Ok(UncleInfo {
        miner: hex_to_fixed_array::<20>(&uncle.miner)?,
        depth: depth as u8,
    })
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path(path);
    {
        let mut file = std::fs::File::create(&tmp)?;
        use std::io::Write;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_matches_v2_magic_envelope() {
        let entries = vec![(
            10,
            BlockMetaAux {
                hash: [1u8; 32],
                gas_used: 42,
                uncles: vec![UncleInfo {
                    miner: [2u8; 20],
                    depth: 1,
                }],
            },
        )];
        let bytes = serialize_file(&entries).unwrap();
        let file: BlockMetaAuxFile = bincode::deserialize(&bytes).unwrap();
        assert_eq!(file.magic, AUX_MAGIC_V2);
        assert_eq!(file.entries, entries);
    }
}
