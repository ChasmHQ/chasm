use chasm_revm_core::{ForkConfig, RemoteDb};
use revm::{database_interface::DatabaseRef, primitives::{Address, U256}};
use serde_json::{json, Value};

fn config(number: u64) -> Value {
    let anchor = json!({
        "chain_id": 1,
        "number": number,
        "hash": format!("0x{}", "11".repeat(32)),
        "genesis_hash": "0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3"
    });
    json!({
        "rpc_url": null,
        "anchor": anchor,
        "block": {
            "number": number,
            "timestamp": 1_710_338_135u64,
            "beneficiary": format!("0x{}", "00".repeat(20)),
            "gas_limit": 30_000_000,
            "base_fee": "0x1",
            "prevrandao": format!("0x{}", "00".repeat(32)),
            "excess_blob_gas": 0
        },
        "strict": true,
        "witness": {
            "version": 1,
            "anchor": anchor,
            "accounts": {}, "storage": {}, "block_hashes": {}, "headers": {}
        }
    })
}

#[test]
fn p3_witness_max_anchor_and_missing_reads_fail_closed() {
    let mut input = config(u64::MAX);
    let hash = input["anchor"]["hash"].as_str().unwrap().to_owned();
    let parent_hash = format!("0x{}", "22".repeat(32));
    input["witness"]["block_hashes"][u64::MAX.to_string()] = json!(hash.clone());
    input["witness"]["block_hashes"][(u64::MAX - 1).to_string()] = json!(parent_hash.clone());
    input["witness"]["headers"][hash] = json!({"number": u64::MAX, "parent_hash": parent_hash});
    let config = ForkConfig::from_json(&input.to_string()).unwrap();
    let db = RemoteDb::new(&config).unwrap();
    assert!(db.block_hash_ref(u64::MAX).is_ok());
    assert!(db.block_hash_ref(u64::MAX - 1).is_ok());
    assert!(db.block_hash_ref(u64::MAX - 2).unwrap_err().to_string().contains("missing offline witness"));
    assert!(db.basic_ref(Address::ZERO).unwrap_err().to_string().contains("missing offline witness"));
    assert!(db.storage_ref(Address::ZERO, U256::ZERO).unwrap_err().to_string().contains("missing offline witness"));
}

#[test]
fn p3_witness_window_boundaries_and_ancestry() {
    let input = config(300);
    let config = ForkConfig::from_json(&input.to_string()).unwrap();
    let db = RemoteDb::new(&config).unwrap();
    assert!(db.block_hash_ref(44).unwrap_err().to_string().contains("missing offline witness"));
    assert!(db.block_hash_ref(43).unwrap_err().to_string().contains("outside anchored window"));
    assert!(db.block_hash_ref(301).unwrap_err().to_string().contains("outside anchored window"));

    let mut invalid = input;
    invalid["witness"]["block_hashes"]["44"] = json!(format!("0x{}", "22".repeat(32)));
    assert!(ForkConfig::from_json(&invalid.to_string()).err().unwrap().to_string().contains("missing witness ancestry"));
}
