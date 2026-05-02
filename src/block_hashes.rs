use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::rpc::{RpcClient, RpcError};

#[derive(Debug, Error)]
pub enum BlockHashesError {
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub async fn write_block_hashes_bin(
    client: &RpcClient,
    output_dir: &Path,
    start_block: u64,
    end_block: u64,
) -> Result<usize, BlockHashesError> {
    let hash_start = start_block.saturating_sub(256);
    let hashes = client.get_block_hashes(hash_start, end_block).await?;

    let mut bytes = Vec::with_capacity(8 + hashes.len() * 40);
    bytes.extend_from_slice(&(hashes.len() as u64).to_le_bytes());
    for (block, hash) in &hashes {
        bytes.extend_from_slice(&block.to_le_bytes());
        bytes.extend_from_slice(hash.as_slice());
    }

    atomic_write_bytes(&output_dir.join("block_hashes.bin"), &bytes)?;
    Ok(hashes.len())
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = tmp_path(path);
    {
        let mut file = File::create(&tmp)?;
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
