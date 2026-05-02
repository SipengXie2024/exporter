use std::path::PathBuf;

use exporter::schema::CacheSnapshotRaw;

#[test]
fn decodes_exported_state_files_from_env() {
    let Some(paths) = std::env::var_os("EXPORTER_DECODE_STATE_FILES") else {
        return;
    };

    let paths = std::env::split_paths(&paths).collect::<Vec<PathBuf>>();
    assert!(!paths.is_empty(), "EXPORTER_DECODE_STATE_FILES is empty");

    for path in paths {
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        bincode::deserialize::<CacheSnapshotRaw>(&bytes)
            .unwrap_or_else(|err| panic!("failed to decode {}: {err}", path.display()));
    }
}
