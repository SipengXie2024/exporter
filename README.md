# exporter

Standalone Ethereum mainnet exporter for the `authdb-evm-bench` bincode input format.
This branch intentionally writes the legacy vec/raw-bytecode state schema consumed by `/home/ubuntu/sipeng/authenticated-storage-benchmarks/authdb-evm-bench`.

Supported target:
- Ethereum mainnet (`chain_id = 1`)

It writes:

```text
states/{N}.bin          bincode v1 authdb-evm-bench CacheSnapshotOnDisk
txs/{N}.bin             bincode v1 BlockBin
headers/{N}.bin         bincode v1 BlockHeaderBin
raw_txs/{N}.bin         bincode v1 RawTxsBin
authorizations/{N}.bin  bincode v1 BlockAuthorizationsBin, only when present
blocks_json/{N}.json    raw eth_getBlockByNumber result
block_hashes.bin        [count: u64_le] [(block_num: u64_le, hash: [u8;32])...]
block_meta_aux.bin       bincode v2 block hash/gas/uncle metadata for authdb-evm-bench
manifest.json
errors.log
```

## Usage

```bash
cargo build --release

./target/release/exporter \
  --chain ethereum \
  --start 13000000 \
  --count 1 \
  --output-dir /tmp/exporter-authdb-smoke \
  --threads 1
```

This branch accepts only `--chain ethereum`. Provide exactly one of `--count` or `--end`.

Default RPC selection:

- Ethereum: `ALCHEMY_URL`, or `https://eth-mainnet.g.alchemy.com/v2/$ALCHEMY_API_KEY`

`--rpc-url` overrides the primary endpoint. `--raw-tx-rpc-url` overrides the endpoint used only for `eth_getRawTransactionByHash`.

## Exported Dataset

Full export writes `states/`, `txs/`, `headers/`, `raw_txs/`, `blocks_json/`, `block_hashes.bin`, `block_meta_aux.bin`, `manifest.json`, and `errors.log`.

`states/{N}.bin` is serialized as the `authdb-evm-bench` legacy vector schema: account maps, storage maps, and code maps are converted into sorted vectors, and bytecode is stored as raw bytes.

`block_meta_aux.bin` is generated for `start-256..=end` because EVM `BLOCKHASH` can query the previous 256 blocks. Pre-Merge blocks also need uncle miner/depth metadata for block rewards; post-Merge blocks normally carry an empty uncle list.

`--codes-only`, `--txs-only`, and `--skip-raw-txs` are rejected by this branch because they do not produce a complete `authdb-evm-bench` dataset.

## Notes

- On-disk encoding uses `bincode = "1.3"` only.
- The prestate is produced by `debug_traceBlockByNumber` with `prestateTracer`, then merged with first-prestate-wins semantics across transactions.
- Alchemy 200-OK JSON-RPC errors mentioning `compute units per second` or `throughput` are treated as retryable rate limits.

## Verification

```bash
cargo test --lib
cargo test --test schema_roundtrip
cargo test --test integration -- --ignored
```

The schema roundtrip test intentionally reads `/home/ubuntu/sipeng/bench_data_base/states/38004930.bin`; it should not be skipped when that fixture is missing.
