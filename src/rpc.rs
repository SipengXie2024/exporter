use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use revm::primitives::B256;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::chains::Chain;
use crate::schema::{
    AccessListItemBin, AuthorizationBin, BlockAuthorizationsBin, BlockBin, BlockHeaderBin,
    RawTxsBin, TxBin,
};
use crate::tracer::TraceFrame;

#[derive(Debug, Error)]
pub enum RpcError {
    #[error("http error: {0}")]
    Http(String),
    #[error("rpc error: {0}")]
    Rpc(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("rate limited")]
    RateLimited,
}

#[derive(Clone)]
pub struct RpcClient {
    http: Client,
    url: String,
    raw_tx_url: String,
    chain: Arc<dyn Chain>,
}

#[derive(Clone, Debug)]
pub struct BlockFetch {
    pub block: BlockBin,
    pub header: BlockHeaderBin,
    pub raw_tx_hashes: Vec<Option<B256>>,
    pub authorizations: Option<BlockAuthorizationsBin>,
    pub raw_json: Value,
}

impl RpcClient {
    pub fn new(url: String, chain: Arc<dyn Chain>) -> Self {
        Self::with_raw_tx_url(url.clone(), url, chain)
    }

    pub fn with_raw_tx_url(url: String, raw_tx_url: String, chain: Arc<dyn Chain>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(64)
            .build()
            .expect("reqwest client");
        Self {
            http,
            url,
            raw_tx_url,
            chain,
        }
    }

    pub fn chain(&self) -> &dyn Chain {
        &*self.chain
    }

    async fn post_json_to<Res: DeserializeOwned>(
        &self,
        url: &str,
        body: &Value,
    ) -> Result<Res, RpcError> {
        let resp = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| RpcError::Http(e.to_string()))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| RpcError::Http(e.to_string()))?;

        if status.as_u16() == 429 || is_rate_limit_message(&text) {
            return Err(RpcError::RateLimited);
        }
        if !status.is_success() {
            return Err(RpcError::Http(format!("http {status}: {text}")));
        }

        serde_json::from_str::<Res>(&text).map_err(|e| RpcError::Parse(e.to_string()))
    }

    async fn post_json_retry<Res: DeserializeOwned>(
        &self,
        body: &Value,
        max_retries: u32,
        base_ms: u64,
    ) -> Result<Res, RpcError> {
        self.post_json_retry_to(&self.url, body, max_retries, base_ms)
            .await
    }

    async fn post_json_retry_to<Res: DeserializeOwned>(
        &self,
        url: &str,
        body: &Value,
        max_retries: u32,
        base_ms: u64,
    ) -> Result<Res, RpcError> {
        for attempt in 0..=max_retries {
            match self.post_json_to(url, body).await {
                Ok(value) => return Ok(value),
                Err(RpcError::RateLimited) if attempt < max_retries => {
                    let factor = 1u64 << attempt.min(16);
                    tokio::time::sleep(Duration::from_millis(base_ms.saturating_mul(factor))).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(RpcError::RateLimited)
    }

    pub async fn call<Res: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Res, RpcError> {
        #[derive(Deserialize)]
        struct Envelope<T> {
            result: Option<T>,
            error: Option<JsonRpcError>,
        }

        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let parsed: Envelope<Res> = self.post_json_retry(&body, 3, 500).await?;
        if let Some(err) = parsed.error {
            return Err(classify_rpc_error(err.message));
        }
        parsed
            .result
            .ok_or_else(|| RpcError::Rpc("missing JSON-RPC result".into()))
    }

    pub async fn debug_trace_block(&self, block: u64) -> Result<Vec<TraceFrame>, RpcError> {
        let hex = format!("0x{block:x}");
        self.call(
            "debug_traceBlockByNumber",
            serde_json::json!([hex, {"tracer": "prestateTracer"}]),
        )
        .await
    }

    pub async fn get_block(&self, block: u64) -> Result<BlockFetch, RpcError> {
        let hex = format!("0x{block:x}");
        let raw_json: Value = self
            .call("eth_getBlockByNumber", serde_json::json!([hex, true]))
            .await?;
        let rpc_block: RpcBlock =
            serde_json::from_value(raw_json.clone()).map_err(|e| RpcError::Parse(e.to_string()))?;
        let mut fetch = parse_block(self.chain(), block, rpc_block)?;
        fetch.raw_json = raw_json;
        Ok(fetch)
    }

    pub async fn get_raw_txs(
        &self,
        block_number: u64,
        hashes: &[Option<B256>],
    ) -> Result<RawTxsBin, RpcError> {
        let mut out = vec![None; hashes.len()];

        let batch_size = self.chain.raw_tx_batch_size().max(1);
        for chunk in hashes
            .iter()
            .enumerate()
            .filter_map(|(idx, hash)| hash.map(|h| (idx, h)))
            .collect::<Vec<_>>()
            .chunks(batch_size)
        {
            let mut pending = vec![chunk.to_vec()];
            while let Some(batch) = pending.pop() {
                match self.get_raw_tx_batch(block_number, &batch, &mut out).await {
                    Ok(()) => {}
                    Err(err) if batch.len() > 1 && should_split_raw_tx_batch(&err) => {
                        let mid = batch.len() / 2;
                        pending.push(batch[mid..].to_vec());
                        pending.push(batch[..mid].to_vec());
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        ensure_all_raw_txs_present(block_number, hashes, &out)?;

        Ok(RawTxsBin {
            block_number,
            enveloped: out,
        })
    }

    async fn get_raw_tx_batch(
        &self,
        block_number: u64,
        chunk: &[(usize, B256)],
        out: &mut [Option<Vec<u8>>],
    ) -> Result<(), RpcError> {
        let reqs: Vec<Value> = chunk
            .iter()
            .map(|(idx, hash)| {
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": idx,
                    "method": "eth_getRawTransactionByHash",
                    "params": [format!("0x{}", hex::encode(hash.as_slice()))],
                })
            })
            .collect();
        let parsed: Vec<BatchEnvelope<String>> = self
            .post_json_retry_to(&self.raw_tx_url, &Value::Array(reqs), 3, 500)
            .await?;
        let expected_ids: BTreeSet<usize> = chunk.iter().map(|(idx, _)| *idx).collect();
        let mut seen_ids = BTreeSet::new();
        for item in parsed {
            if let Some(err) = item.error {
                return Err(classify_rpc_error(err.message));
            }
            let id = item
                .id
                .as_ref()
                .and_then(value_to_usize)
                .ok_or_else(|| RpcError::Parse("batch response missing id".into()))?;
            if id >= out.len() {
                return Err(RpcError::Parse(format!(
                    "batch response id out of range: {id}"
                )));
            }
            if !expected_ids.contains(&id) {
                return Err(RpcError::Rpc(format!(
                    "unexpected eth_getRawTransactionByHash response id {id} for block {block_number}"
                )));
            }
            if !seen_ids.insert(id) {
                return Err(RpcError::Rpc(format!(
                    "duplicate eth_getRawTransactionByHash response for block {block_number} tx index {id}"
                )));
            }
            let raw = item.result.ok_or_else(|| {
                RpcError::Rpc(format!(
                    "eth_getRawTransactionByHash returned null for block {block_number} non-deposit tx index {id}"
                ))
            })?;
            let raw_bytes = hex_to_bytes(&raw)?;
            if raw_bytes.is_empty() {
                return Err(RpcError::Rpc(format!(
                    "eth_getRawTransactionByHash returned empty raw tx for block {block_number} non-deposit tx index {id}"
                )));
            }
            out[id] = Some(raw_bytes);
        }
        ensure_expected_ids_seen(&expected_ids, &seen_ids, |id| {
            format!(
                "missing eth_getRawTransactionByHash response for block {block_number} tx index {id}"
            )
        })?;
        Ok(())
    }

    pub async fn get_block_hashes(
        &self,
        start: u64,
        end: u64,
    ) -> Result<Vec<(u64, B256)>, RpcError> {
        if start > end {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity((end - start + 1) as usize);
        let nums: Vec<u64> = (start..=end).collect();
        let batch_size = self.chain.block_hash_batch_size().max(1);
        for chunk in nums.chunks(batch_size) {
            let mut pending = vec![chunk.to_vec()];
            while let Some(batch) = pending.pop() {
                match self.get_block_hash_batch(&batch).await {
                    Ok(got) => {
                        out.extend(got);
                        let pause_ms = self.chain.block_hash_batch_pause_ms();
                        if pause_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                        }
                    }
                    Err(err) if batch.len() > 1 && is_batch_too_large_error(&err) => {
                        let mid = batch.len() / 2;
                        pending.push(batch[mid..].to_vec());
                        pending.push(batch[..mid].to_vec());
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        out.sort_by_key(|(block, _)| *block);
        ensure_block_hash_coverage(start, end, &out)?;
        Ok(out)
    }

    async fn get_block_hash_batch(&self, blocks: &[u64]) -> Result<Vec<(u64, B256)>, RpcError> {
        let reqs: Vec<Value> = blocks
            .iter()
            .map(|block| {
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": block,
                    "method": "eth_getBlockByNumber",
                    "params": [format!("0x{block:x}"), false],
                })
            })
            .collect();
        let parsed: Vec<BatchEnvelope<RpcBlockHashOnly>> =
            self.post_json_retry(&Value::Array(reqs), 8, 1_000).await?;
        let expected_blocks: BTreeSet<u64> = blocks.iter().copied().collect();
        let mut seen_blocks = BTreeSet::new();
        let mut got = Vec::with_capacity(parsed.len());
        for item in parsed {
            if let Some(err) = item.error {
                return Err(classify_rpc_error(err.message));
            }
            let block = item
                .id
                .as_ref()
                .and_then(value_to_u64)
                .ok_or_else(|| RpcError::Parse("block hash response missing id".into()))?;
            let result = item
                .result
                .ok_or_else(|| RpcError::Rpc(format!("missing block result for {block}")))?;
            if !expected_blocks.contains(&block) {
                return Err(RpcError::Rpc(format!(
                    "unexpected eth_getBlockByNumber response id {block} while fetching block hashes"
                )));
            }
            if !seen_blocks.insert(block) {
                return Err(RpcError::Rpc(format!(
                    "duplicate eth_getBlockByNumber response for block {block}"
                )));
            }
            got.push((block, hex_to_b256(&result.hash)?));
        }
        ensure_expected_ids_seen(&expected_blocks, &seen_blocks, |block| {
            format!("missing eth_getBlockByNumber response for block {block}")
        })?;
        got.sort_by_key(|(block, _)| *block);
        Ok(got)
    }
}

fn is_batch_too_large_error(err: &RpcError) -> bool {
    let message = err.to_string().to_ascii_lowercase();
    message.contains("batch of more than")
        || message.contains("batch") && message.contains("not allowed")
        || message.contains("request timeout")
        || message.contains("insufficient results")
        || message.contains("relayreceiver is disabled")
}

fn should_split_raw_tx_batch(err: &RpcError) -> bool {
    let message = err.to_string().to_ascii_lowercase();
    is_batch_too_large_error(err)
        || message.contains("eth_getrawtransactionbyhash returned null")
        || message.contains("http 503")
        || message.contains("service unavailable")
        || message.contains("invalid type: map, expected a sequence")
}

fn ensure_expected_ids_seen<T, F>(
    expected: &BTreeSet<T>,
    seen: &BTreeSet<T>,
    missing_message: F,
) -> Result<(), RpcError>
where
    T: Ord + Copy,
    F: Fn(T) -> String,
{
    for id in expected {
        if !seen.contains(id) {
            return Err(RpcError::Rpc(missing_message(*id)));
        }
    }
    Ok(())
}

fn ensure_all_raw_txs_present(
    block_number: u64,
    hashes: &[Option<B256>],
    out: &[Option<Vec<u8>>],
) -> Result<(), RpcError> {
    if hashes.len() != out.len() {
        return Err(RpcError::Rpc(format!(
            "raw tx output length mismatch for block {block_number}: hashes={} out={}",
            hashes.len(),
            out.len()
        )));
    }
    for (idx, hash) in hashes.iter().enumerate() {
        if hash.is_some() && out[idx].is_none() {
            return Err(RpcError::Rpc(format!(
                "missing eth_getRawTransactionByHash response for block {block_number} tx index {idx}"
            )));
        }
    }
    Ok(())
}

fn ensure_block_hash_coverage(
    start: u64,
    end: u64,
    entries: &[(u64, B256)],
) -> Result<(), RpcError> {
    let mut seen = BTreeSet::new();
    for (block, _) in entries {
        if *block < start || *block > end {
            return Err(RpcError::Rpc(format!(
                "unexpected block hash entry {block} outside requested range {start}..={end}"
            )));
        }
        if !seen.insert(*block) {
            return Err(RpcError::Rpc(format!(
                "duplicate block hash response for block {block}"
            )));
        }
    }
    let expected_len = end
        .checked_sub(start)
        .and_then(|n| n.checked_add(1))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| RpcError::Rpc(format!("block hash range too large: {start}..={end}")))?;
    for block in start..=end {
        if !seen.contains(&block) {
            return Err(RpcError::Rpc(format!(
                "missing eth_getBlockByNumber response for block {block}"
            )));
        }
    }
    if entries.len() != expected_len {
        return Err(RpcError::Rpc(format!(
            "block hash response count mismatch for {start}..={end}: got {}, expected {expected_len}",
            entries.len()
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct JsonRpcError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct BatchEnvelope<T> {
    id: Option<Value>,
    result: Option<T>,
    error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcBlock {
    number: String,
    hash: String,
    #[serde(default)]
    miner: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    base_fee_per_gas: Option<String>,
    timestamp: String,
    gas_limit: String,
    #[serde(rename = "mixHash", default)]
    mix_hash: Option<String>,
    #[serde(default)]
    difficulty: Option<String>,
    #[serde(default)]
    transactions: Vec<RpcTx>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcBlockHashOnly {
    hash: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcTx {
    #[serde(default)]
    r#type: Option<Value>,
    hash: String,
    from: String,
    #[serde(default)]
    to: Option<String>,
    gas: String,
    #[serde(default)]
    gas_price: Option<String>,
    #[serde(default)]
    max_fee_per_gas: Option<String>,
    #[serde(default)]
    max_priority_fee_per_gas: Option<String>,
    #[serde(default)]
    max_fee_per_blob_gas: Option<String>,
    value: String,
    #[serde(default)]
    input: Option<String>,
    #[serde(default)]
    data: Option<String>,
    nonce: String,
    #[serde(default)]
    chain_id: Option<Value>,
    #[serde(default)]
    access_list: Option<Vec<RpcAccessListItem>>,
    #[serde(default)]
    source_hash: Option<String>,
    #[serde(default)]
    mint: Option<String>,
    #[serde(default)]
    is_system_tx: Option<bool>,
    #[serde(default)]
    authorization_list: Option<Vec<RpcAuthorization>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcAccessListItem {
    address: String,
    #[serde(default)]
    storage_keys: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcAuthorization {
    chain_id: Value,
    address: String,
    nonce: Value,
    y_parity: Value,
    r: String,
    s: String,
}

fn parse_block(chain: &dyn Chain, expected: u64, block: RpcBlock) -> Result<BlockFetch, RpcError> {
    let number = parse_u64_hex(&block.number)?;
    if number != expected {
        return Err(RpcError::Parse(format!(
            "block number mismatch: expected {expected}, got {number}"
        )));
    }

    let beneficiary = block
        .miner
        .as_deref()
        .or(block.author.as_deref())
        .ok_or_else(|| RpcError::Parse("missing miner/author".into()))
        .and_then(hex_to_fixed_array::<20>)?;
    let header = BlockHeaderBin {
        block_number: expected,
        beneficiary,
        base_fee_per_gas: block
            .base_fee_per_gas
            .as_deref()
            .map(parse_u128_hex)
            .transpose()?
            .unwrap_or(0),
        timestamp: parse_u64_hex(&block.timestamp)?,
        gas_limit: parse_u64_hex(&block.gas_limit)?,
        prevrandao: chain.prevrandao(block.mix_hash.as_deref(), block.difficulty.as_deref())?,
    };

    let mut txs = Vec::with_capacity(block.transactions.len());
    let mut raw_tx_hashes = Vec::with_capacity(block.transactions.len());
    let mut tx_authorizations = Vec::new();

    for (idx, tx) in block.transactions.into_iter().enumerate() {
        let tx_type = tx
            .r#type
            .as_ref()
            .map(parse_u64_value)
            .transpose()?
            .unwrap_or(0) as u8;
        raw_tx_hashes.push(if chain.is_deposit_tx(tx_type) {
            None
        } else {
            Some(hex_to_b256(&tx.hash)?)
        });
        if tx_type == 4 {
            let auth_list = tx.authorization_list.as_ref().ok_or_else(|| {
                RpcError::Parse(format!(
                    "missing authorizationList for EIP-7702 tx at block {expected} index {idx}"
                ))
            })?;
            if auth_list.is_empty() {
                return Err(RpcError::Parse(format!(
                    "empty authorizationList for EIP-7702 tx at block {expected} index {idx}"
                )));
            }
            let authorizations = auth_list
                .iter()
                .map(parse_authorization)
                .collect::<Result<Vec<_>, _>>()?;
            tx_authorizations.push((idx, authorizations));
        } else if let Some(auth_list) = tx.authorization_list.as_ref() {
            if !auth_list.is_empty() {
                let authorizations = auth_list
                    .iter()
                    .map(parse_authorization)
                    .collect::<Result<Vec<_>, _>>()?;
                tx_authorizations.push((idx, authorizations));
            }
        }

        txs.push(parse_tx(chain, tx_type, tx)?);
    }

    let authorizations = if tx_authorizations.is_empty() {
        None
    } else {
        Some(BlockAuthorizationsBin {
            block_number: expected,
            tx_authorizations,
        })
    };

    let _ = hex_to_b256(&block.hash)?;
    Ok(BlockFetch {
        block: BlockBin {
            block_number: expected,
            txs,
        },
        header,
        raw_tx_hashes,
        authorizations,
        raw_json: Value::Null,
    })
}

fn parse_tx(chain: &dyn Chain, tx_type: u8, tx: RpcTx) -> Result<TxBin, RpcError> {
    let gas_price = tx
        .max_fee_per_gas
        .as_deref()
        .or(tx.gas_price.as_deref())
        .map(parse_u128_hex)
        .transpose()?
        .unwrap_or(0);
    let input = tx.input.as_deref().or(tx.data.as_deref()).unwrap_or("0x");
    let access_list = tx
        .access_list
        .unwrap_or_default()
        .into_iter()
        .map(|item| {
            let storage_keys = item
                .storage_keys
                .iter()
                .map(|slot| hex_to_fixed_array::<32>(slot))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(AccessListItemBin {
                address: hex_to_fixed_array::<20>(&item.address)?,
                storage_keys,
            })
        })
        .collect::<Result<Vec<_>, RpcError>>()?;

    let is_deposit = chain.is_deposit_tx(tx_type);
    Ok(TxBin {
        tx_type,
        caller: hex_to_fixed_array::<20>(&tx.from)?,
        gas_limit: parse_u64_hex(&tx.gas)?,
        gas_price,
        to: tx.to.as_deref().map(hex_to_fixed_array::<20>).transpose()?,
        value: hex_to_fixed_array::<32>(&tx.value)?,
        data: hex_to_bytes(input)?,
        nonce: parse_u64_hex(&tx.nonce)?,
        chain_id: tx.chain_id.as_ref().map(parse_u64_value).transpose()?,
        access_list,
        gas_priority_fee: tx
            .max_priority_fee_per_gas
            .as_deref()
            .map(parse_u128_hex)
            .transpose()?,
        max_fee_per_blob_gas: tx
            .max_fee_per_blob_gas
            .as_deref()
            .map(parse_u128_hex)
            .transpose()?
            .unwrap_or(0),
        source_hash: tx
            .source_hash
            .as_deref()
            .map(hex_to_fixed_array::<32>)
            .transpose()?,
        mint: tx
            .mint
            .as_deref()
            .map(hex_to_fixed_array::<32>)
            .transpose()?,
        is_system_tx: tx.is_system_tx.unwrap_or(false)
            || (is_deposit && tx.is_system_tx.unwrap_or(false)),
    })
}

fn parse_authorization(auth: &RpcAuthorization) -> Result<AuthorizationBin, RpcError> {
    Ok(AuthorizationBin {
        chain_id: parse_u64_value(&auth.chain_id)?,
        address: hex_to_fixed_array::<20>(&auth.address)?,
        nonce: parse_u64_value(&auth.nonce)?,
        y_parity: parse_u64_value(&auth.y_parity)? as u8,
        r: hex_to_fixed_array::<32>(&auth.r)?,
        s: hex_to_fixed_array::<32>(&auth.s)?,
    })
}

pub fn classify_rpc_error(message: String) -> RpcError {
    if is_rate_limit_message(&message) {
        RpcError::RateLimited
    } else {
        RpcError::Rpc(message)
    }
}

pub fn is_rate_limit_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("request limit")
        || lower.contains("rps limit")
        || lower.contains("compute units per second")
        || lower.contains("throughput")
}

pub fn strip_hex(s: &str) -> &str {
    s.strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s)
}

pub fn hex_to_bytes(s: &str) -> Result<Vec<u8>, RpcError> {
    let stripped = strip_hex(s);
    if stripped.is_empty() {
        return Ok(Vec::new());
    }
    let owned;
    let hex = if stripped.len() % 2 == 1 {
        owned = format!("0{stripped}");
        owned.as_str()
    } else {
        stripped
    };
    hex::decode(hex).map_err(|e| RpcError::Parse(e.to_string()))
}

pub fn hex_to_fixed_array<const N: usize>(s: &str) -> Result<[u8; N], RpcError> {
    let bytes = hex_to_bytes(s)?;
    if bytes.len() > N {
        return Err(RpcError::Parse(format!(
            "hex value is {} bytes, expected at most {N}",
            bytes.len()
        )));
    }
    let mut out = [0u8; N];
    out[N - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}

pub fn hex_to_b256(s: &str) -> Result<B256, RpcError> {
    Ok(B256::from(hex_to_fixed_array::<32>(s)?))
}

pub fn parse_u64_hex(s: &str) -> Result<u64, RpcError> {
    u64::from_str_radix(strip_hex(s), 16).map_err(|e| RpcError::Parse(e.to_string()))
}

pub fn parse_u128_hex(s: &str) -> Result<u128, RpcError> {
    u128::from_str_radix(strip_hex(s), 16).map_err(|e| RpcError::Parse(e.to_string()))
}

pub fn parse_u64_value(value: &Value) -> Result<u64, RpcError> {
    value_to_u64(value).ok_or_else(|| RpcError::Parse(format!("expected u64-like value: {value}")))
}

fn value_to_usize(value: &Value) -> Option<usize> {
    value_to_u64(value).and_then(|n| usize::try_from(n).ok())
}

fn value_to_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if s.starts_with("0x") || s.starts_with("0X") => parse_u64_hex(s).ok(),
        Value::String(s) => s.parse::<u64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_alchemy_throughput_200_ok_error_as_rate_limited() {
        assert!(matches!(
            classify_rpc_error(
                "Your app has exceeded its compute units per second capacity".into()
            ),
            RpcError::RateLimited
        ));
        assert!(matches!(
            classify_rpc_error("throughput exceeded".into()),
            RpcError::RateLimited
        ));
        assert!(matches!(
            classify_rpc_error("5/second request limit reached".into()),
            RpcError::RateLimited
        ));
        assert!(matches!(
            classify_rpc_error("You've exceeded the RPS limit".into()),
            RpcError::RateLimited
        ));
    }

    #[test]
    fn parses_odd_length_quantities() {
        assert_eq!(hex_to_fixed_array::<2>("0xf").unwrap(), [0, 15]);
        assert_eq!(hex_to_bytes("0xabc").unwrap(), vec![0x0a, 0xbc]);
    }

    #[test]
    fn raw_tx_coverage_reports_missing_non_deposit_index() {
        let hashes = vec![Some(B256::ZERO), None, Some(B256::repeat_byte(0x11))];
        let out = vec![Some(vec![0x01]), None, None];

        let err = ensure_all_raw_txs_present(42, &hashes, &out).unwrap_err();

        assert!(matches!(err, RpcError::Rpc(_)));
        assert!(err
            .to_string()
            .contains("missing eth_getRawTransactionByHash response for block 42 tx index 2"));
    }

    #[test]
    fn block_hash_coverage_reports_missing_block() {
        let entries = vec![(10, B256::repeat_byte(0x10)), (12, B256::repeat_byte(0x12))];

        let err = ensure_block_hash_coverage(10, 12, &entries).unwrap_err();

        assert!(matches!(err, RpcError::Rpc(_)));
        assert!(err
            .to_string()
            .contains("missing eth_getBlockByNumber response for block 11"));
    }

    #[test]
    fn detects_batch_too_large_errors() {
        let err = RpcError::Http(
            "Batch of more than 3 requests are not allowed on free tier".to_string(),
        );
        assert!(is_batch_too_large_error(&err));

        let err = RpcError::Rpc("method not found".to_string());
        assert!(!is_batch_too_large_error(&err));

        let err = RpcError::Http("http 503 Service Unavailable".to_string());
        assert!(should_split_raw_tx_batch(&err));
    }
}
