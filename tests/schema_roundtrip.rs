use exporter::schema::{BytecodeV86, CacheSnapshotRaw};
use revm::state::Bytecode;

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

        if let BytecodeV86::Eip7702 { raw, version, .. } = code1 {
            assert_eq!(*version, 0);
            assert_eq!(raw.get(2), Some(&0));
        }
    }
}
