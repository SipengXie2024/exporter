# exporter

Standalone multi-chain exporter for the `mvcache-validate` bincode v1 input format.

Supported chains:
- Ethereum
- Base
- Arbitrum
- BSC

It writes:

```text
states/{N}.bin          bincode v1 CacheSnapshotRaw
txs/{N}.bin             bincode v1 BlockBin
headers/{N}.bin         bincode v1 BlockHeaderBin
raw_txs/{N}.bin         bincode v1 RawTxsBin
authorizations/{N}.bin  bincode v1 BlockAuthorizationsBin, only when present
blocks_json/{N}.json    raw eth_getBlockByNumber result
block_hashes.bin        [count: u64_le] [(block_num: u64_le, hash: [u8;32])...]
manifest.json
errors.log
```

## Usage

```bash
cargo build --release

./target/release/exporter \
  --chain base \
  --start 38004930 \
  --count 1 \
  --output-dir /tmp/exporter-smoke-base \
  --threads 1
```

`--chain` is one of `ethereum`, `base`, `arbitrum`, or `bsc`. Provide exactly one of `--count` or `--end`.

Default RPC selection:

- Ethereum: `ALCHEMY_URL`, or `https://eth-mainnet.g.alchemy.com/v2/$ALCHEMY_API_KEY`
- Base: `ALCHEMY_BASE_MAINNET_RPC_URL`
- BSC primary trace/block endpoint: `https://bsc.drpc.org`
- BSC raw transaction endpoint: `https://bsc-pokt.nodies.app`

`--rpc-url` overrides the primary endpoint. `--raw-tx-rpc-url` overrides the endpoint used only
for `eth_getRawTransactionByHash`. This is useful on BSC, where the default primary endpoint
supports `debug_traceBlockByNumber` but blocks raw transaction fetches, while the default raw-tx
endpoint serves historical raw transaction bytes.

## Common modes

- Full export: writes `states/`, `txs/`, `headers/`, `blocks_json/`, and optionally `raw_txs/`.
- `--codes-only`: restores only bytecode coverage into minimal `states/{N}.bin`.
- `--txs-only`: restores only `txs/{N}.bin` when `states/{N}.bin` already exist.
- `--skip-raw-txs`: keeps full prestate export but skips `raw_txs/` output.

## Notes

- On-disk encoding uses `bincode = "1.3"` only.
- The prestate is produced by `debug_traceBlockByNumber` with `prestateTracer`, then merged with first-prestate-wins semantics across transactions.
- Base deposit transactions (`type = 0x7e`) are represented as `None` in `raw_txs/{N}.bin` because `eth_getRawTransactionByHash` returns `null`.
- BSC Parlia can apply validator-related state changes at block boundaries that are not represented as normal block transactions. The exporter logs trace/tx count mismatches for BSC and does not synthesize phantom transactions.
- Alchemy 200-OK JSON-RPC errors mentioning `compute units per second` or `throughput` are treated as retryable rate limits.

## Codes-only mode (`--codes-only`)

Skips `eth_getBlockByNumber`, raw_tx fetch, blocks_json, authorizations and block_hashes.
Only calls `debug_traceBlockByNumber` and writes a minimal `states/{N}.bin` whose
`accounts` map is empty and `codes` map is populated. CU cost on the upstream provider
is unchanged (the trace call is the same), but on-disk size drops and the per-block
RPC overhead drops by one call.

Useful when extending an existing corpus's bytecode coverage at minimum disk and
fewer auxiliary RPC calls. Trade-off: the prestate accounts and storage produced by
the trace are **discarded**, so re-acquiring them later requires re-paying the same
CU.

## Txs-only mode (`--txs-only`)

Skips `debug_traceBlockByNumber`, headers, raw tx fetch, blocks_json, authorizations
and block_hashes. Only calls `eth_getBlockByNumber` and writes `txs/{N}.bin` as
`BlockBin` bincode v1.

Useful when `states/{N}.bin` already exist and only the transaction view needs to be
restored for consumers like revmc `BinLoader`.

## TODO

- Backfill full `states/`, `txs/`, `headers/`, `raw_txs/`, `blocks_json/`,
  `authorizations/`, `block_hashes.bin` for the codes-only 9K segments now
  merged into `/home/ubuntu/sipeng/bench_data_eth/` (ETH `23001000..=23009999`)
  and `/home/ubuntu/sipeng/bench_data_bsc/` (BSC `~96060062..=~96069061`,
  re-linked to the contiguous view `95898884..=95907883`). Re-run the
  exporter on the same ranges WITHOUT `--codes-only`. CU cost is the same as
  the original codes-only run because the prestate trace is the dominant
  expense; the only added cost is one cheap `eth_getBlockByNumber` per block.

## Verification

```bash
cargo test --lib
cargo test --test schema_roundtrip
cargo test --test integration -- --ignored
```

The schema roundtrip test intentionally reads `/home/ubuntu/sipeng/bench_data_base/states/38004930.bin`; it should not be skipped when that fixture is missing.
