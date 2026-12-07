//! Verified contracts opened by address, without building them: the ABI,
//! source and storage layout come from Sourcify (cached under
//! `.chasm/sources/<chain>/`). A proxy is imported with its implementation's
//! ABI and bound to the proxy address. Imports are listed in
//! `.chasm/imports.json` and reloaded from the cache when the project opens.
use super::session::{ContractItem, FunctionInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub chain: u64,
    /// Address the tab calls (the proxy, for a proxy).
    pub address: String,
    /// Address whose verified source supplies the ABI (the implementation).
    pub source: String,
    /// How the two relate, for the Details pane.
    pub note: String,
}

/// One imported contract, ready for the Contracts list.
pub struct Imported {
    pub import: Import,
    pub contract: ContractItem,
    pub layout: Option<Value>,
    pub origin: String,
}

fn list_path(workspace: &Path) -> PathBuf {
    workspace.join(".chasm").join("imports.json")
}

fn normalized_address(address: &str) -> Result<String, String> {
    let address = address.parse::<ethers::types::Address>().map_err(|_| "Invalid address in the import list.".to_string())?;
    Ok(format!("{address:#x}"))
}

fn normalize_import(mut import: Import) -> Result<Import, String> {
    import.address = normalized_address(&import.address)?;
    import.source = normalized_address(&import.source)?;
    Ok(import)
}

pub fn saved(workspace: &Path) -> Result<Vec<Import>, String> {
    let bytes = match std::fs::read(list_path(workspace)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Could not read the import list: {error}")),
    };
    let imports: Vec<Import> = serde_json::from_slice(&bytes).map_err(|error| format!("Invalid import list: {error}"))?;
    imports.into_iter().map(normalize_import).collect()
}

pub fn save(workspace: &Path, imports: &[Import]) -> Result<(), String> {
    let path = list_path(workspace);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let imports = imports.iter().cloned().map(normalize_import).collect::<Result<Vec<_>, _>>()?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("Invalid import list path.")?).map_err(|error| error.to_string())?;
    serde_json::to_writer_pretty(temp.as_file_mut(), &imports).map_err(|error| error.to_string())?;
    temp.as_file().sync_all().map_err(|error| error.to_string())?;
    temp.persist(&path).map_err(|error| error.to_string())?;
    Ok(())
}

/// A Contracts entry from a cached Sourcify answer. The short address is a
/// display label only; it is not unique and does not establish provenance.
pub fn from_answer(import: &Import, answer: &Value) -> Result<Imported, String> {
    let import = normalize_import(import.clone())?;
    if answer["verified"] != true {
        return Err(format!("{} is not verified on Sourcify for chain {}.", import.source, import.chain));
    }
    let base = answer["name"].as_str().filter(|name| !name.is_empty()).ok_or("Sourcify gave no contract name.")?;
    let abi_json = answer["abi"].clone();
    let abi: ethers::abi::Abi = serde_json::from_value(abi_json.clone()).map_err(|error| format!("Sourcify's ABI for {} does not parse: {error}", import.source))?;
    let functions = abi_json
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["type"] == "function")
        .filter_map(|entry| {
            let params: Vec<(String, String)> = entry["inputs"].as_array()?.iter().map(|input| (input["name"].as_str().unwrap_or("").to_string(), type_label(input))).collect();
            Some(FunctionInfo {
                name: entry["name"].as_str()?.to_string(),
                inputs: params.iter().map(|(name, kind)| format!("{kind} {name}").trim().to_string()).collect::<Vec<_>>().join(", "),
                mutability: entry["stateMutability"].as_str().unwrap_or("").to_string(),
                params,
            })
        })
        .collect();
    let short = &import.address[import.address.len() - 4..];
    let name = format!("{base}@{short}");
    let origin = format!(
        "Sourcify ({} match, solc {}) for {} on chain {}{}",
        answer["match"].as_str().unwrap_or("verified"),
        answer["compilerVersion"].as_str().unwrap_or("?"),
        import.source,
        import.chain,
        if import.note.is_empty() { String::new() } else { format!("; {}", import.note) }
    );
    Ok(Imported {
        import: import.clone(),
        contract: ContractItem {
            artifact_id: Some(super::contract_state::ArtifactId::from_parts(&serde_json::json!({
                "version": 1, "origin": "sourcify", "chain": import.chain,
                "address": import.address, "source": import.source, "abi": abi_json,
                "storage_layout": answer.get("storageLayout"),
            }))),
            abi,
            name,
            kind: "src".into(),
            functions,
            bytecode: String::new(),
            constructor_sig: String::new(),
            constructor: None,
            constructor_error: Some("Imported from a verified address; it is attached, not deployed from here.".into()),
        },
        layout: answer["storageLayout"].as_object().map(|_| answer["storageLayout"].clone()),
        origin,
    })
}

/// Solidity type of an ABI parameter, with tuples spelled out.
fn type_label(param: &Value) -> String {
    let kind = param["type"].as_str().unwrap_or("");
    match kind.strip_prefix("tuple") {
        Some(suffix) => format!("({}){suffix}", param["components"].as_array().into_iter().flatten().map(type_label).collect::<Vec<_>>().join(",")),
        None => kind.to_string(),
    }
}

/// Imports reloaded from the Sourcify cache only: no network on open. Only
/// imports of `chain` load; with no chain (a local chain, or a fork whose
/// source chain is still unknown) none do — a contract that lives on another
/// chain must never be listed as callable here.
pub fn reload(workspace: &Path, chain: Option<u64>) -> Vec<Imported> {
    let Some(chain) = chain else { return Vec::new() };
    saved(workspace).unwrap_or_default()
        .into_iter()
        .filter(|import| import.chain == chain)
        .filter_map(|import| {
            let path = workspace.join(".chasm").join("sources").join(import.chain.to_string()).join(format!("{}.json", import.source));
            let answer: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            from_answer(&import, &answer).ok()
        })
        .collect()
}

/// Addresses of the chain's imports that the node has no code for: they were
/// verified at other blocks, and this fork (an older block, or another chain
/// after a profile switch) cannot call them. Read from the node with bounded
/// retries; used for one boot-time notice.
pub async fn missing_code(workspace: &Path, rpc: &str, chain: Option<u64>) -> Vec<String> {
    let Some(chain) = chain else { return Vec::new() };
    let client = match reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build() {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let mut missing = Vec::new();
    for import in saved(workspace).unwrap_or_default().into_iter().filter(|import| import.chain == chain).take(32) {
        let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"eth_getCode","params":[import.address, "latest"]});
        let code = match super::retry::send(|| client.post(rpc).json(&body)).await {
            Ok(response) => match response.json::<Value>().await {
                Ok(value) => value["result"].as_str().unwrap_or_default().to_string(),
                Err(_) => String::new(),
            },
            Err(_) => String::new(),
        };
        if code == "0x" {
            missing.push(import.address);
        }
    }
    missing
}

/// Looks the address up: proxy first (on the workspace node), then Sourcify
/// for the code that actually runs.
pub async fn fetch(workspace: &Path, rpc: &str, chain: u64, address: &str) -> Result<Imported, String> {
    let address = address.trim().parse::<ethers::types::Address>().map_err(|_| "Enter an exact 20-byte address.".to_string())?;
    let address = format!("{address:#x}");
    let proxy = super::proxy::detect(rpc, &address, "latest").await?;
    let (source, note) = match &proxy {
        Some(proxy) => (proxy.implementation.clone(), proxy.describe(&address)),
        None => (address.clone(), String::new()),
    };
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build().map_err(|error| error.to_string())?;
    let answer = super::sourcify::lookup(&client, workspace, chain, &source).await?;
    from_answer(&Import { chain, address, source, note }, &answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer() -> Value {
        json!({
            "verified": true, "match": "exact_match", "name": "Vault", "compilerVersion": "0.8.20+commit.a1b79de6",
            "abi": [
                {"type":"function","name":"deposit","stateMutability":"nonpayable","inputs":[{"name":"amount","type":"uint256"}],"outputs":[]},
                {"type":"function","name":"setRoute","stateMutability":"nonpayable","inputs":[{"name":"route","type":"tuple[]","components":[{"name":"to","type":"address"},{"name":"fee","type":"uint24"}]}],"outputs":[]},
                {"type":"event","name":"Deposit","inputs":[],"anonymous":false}
            ],
            "storageLayout": {"storage": [], "types": {}},
        })
    }

    #[test]
    fn a_verified_answer_becomes_a_named_contract_with_its_origin() {
        let import = Import { chain: 1, address: "0x00000000000000000000000000000000000000aa".into(), source: "0x00000000000000000000000000000000000000bb".into(), note: "proxy".into() };
        let imported = from_answer(&import, &answer()).unwrap();
        assert_eq!(imported.contract.name, "Vault@00aa");
        let other = Import { source: "0x00000000000000000000000000000000000000cc".into(), ..import.clone() };
        assert_ne!(imported.contract.artifact_id, from_answer(&other, &answer()).unwrap().contract.artifact_id);
        let mut changed = answer();
        changed["abi"][0]["name"] = json!("other");
        assert_ne!(imported.contract.artifact_id, from_answer(&import, &changed).unwrap().contract.artifact_id);
        assert_eq!(imported.contract.functions.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["deposit", "setRoute"]);
        assert_eq!(imported.contract.functions[1].params[0].1, "(address,uint24)[]");
        assert!(imported.layout.is_some());
        assert!(imported.origin.contains("exact_match") && imported.origin.contains("0x00000000000000000000000000000000000000bb") && imported.origin.contains("proxy"));
        let unverified = from_answer(&import, &json!({"verified": false})).err().unwrap();
        assert!(unverified.contains("not verified"));
    }

    #[test]
    fn imports_reload_from_the_cache_without_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let import = Import { chain: 1, address: "0x00000000000000000000000000000000000000aa".into(), source: "0x00000000000000000000000000000000000000aa".into(), note: String::new() };
        let sepolia = Import { chain: 11155111, address: "0x00000000000000000000000000000000000000aa".into(), source: "0x00000000000000000000000000000000000000aa".into(), note: String::new() };
        save(dir.path(), &[import.clone(), sepolia.clone()]).unwrap();
        assert!(reload(dir.path(), Some(1)).is_empty(), "nothing cached yet");
        let cache = dir.path().join(".chasm/sources/1");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("0x00000000000000000000000000000000000000aa.json"), answer().to_string()).unwrap();
        let reloaded = reload(dir.path(), Some(1));
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].import, import);
        // A fork of another chain loads none of this chain's imports.
        assert!(reload(dir.path(), Some(11155111)).is_empty());
        // A local chain, or a fork whose chain is unknown, loads none.
        assert!(reload(dir.path(), None).is_empty());
        // The import records its chain, so names can carry it when two
        // chains' imports collide.
        assert!(reloaded[0].origin.contains("chain 1"));
    }

    #[test]
    fn malformed_import_addresses_are_rejected_before_cache_access() {
        let dir = tempfile::tempdir().unwrap();
        let import = Import { chain: 1, address: "x".into(), source: "../../outside".into(), note: String::new() };
        assert!(from_answer(&import, &answer()).is_err());
        assert!(save(dir.path(), &[import.clone()]).is_err());
        std::fs::write(list_path(dir.path()), serde_json::to_vec(&vec![import]).unwrap()).unwrap();
        assert!(saved(dir.path()).is_err());
        assert!(reload(dir.path(), Some(1)).is_empty());
    }

    #[test]
    fn corrupt_import_list_is_not_treated_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".chasm")).unwrap();
        let path = list_path(dir.path());
        let bytes = b"{broken";
        std::fs::write(&path, bytes).unwrap();
        assert!(saved(dir.path()).is_err());
        assert!(reload(dir.path(), Some(1)).is_empty());
        assert_eq!(std::fs::read(path).unwrap(), bytes.to_vec());
    }

    #[test]
    fn imports_carry_their_chain_for_unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let import = Import { chain: 1, address: "0x00000000000000000000000000000000000000aa".into(), source: "0x00000000000000000000000000000000000000aa".into(), note: String::new() };
        save(dir.path(), &[import]).unwrap();
        let cache = dir.path().join(".chasm/sources/1");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("0x00000000000000000000000000000000000000aa.json"), answer().to_string()).unwrap();
        assert_eq!(reload(dir.path(), Some(1))[0].import.chain, 1);
        // missing_code only ever reads the chain it is given; none here.
        let none = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(missing_code(dir.path(), "http://127.0.0.1:1", None));
        assert!(none.is_empty());
    }
}
