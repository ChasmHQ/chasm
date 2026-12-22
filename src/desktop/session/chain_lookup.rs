//! Explorer lookups: blocks, transactions and addresses read from the node.
use super::*;

pub fn classify_chain_query(query: &str) -> ChainQuery {
    let query = query.trim();
    if is_address(query) {
        ChainQuery::Address(query.to_string())
    } else if is_hash(query) {
        ChainQuery::Hash(query.to_string())
    } else if !query.is_empty() && query.chars().all(|ch| ch.is_ascii_digit()) {
        ChainQuery::BlockNumber(query.to_string())
    } else {
        ChainQuery::Invalid
    }
}

fn is_address(value: &str) -> bool {
    value.len() == 42
        && value.starts_with("0x")
        && value[2..].chars().all(|ch| ch.is_ascii_hexdigit())
}

fn is_hash(value: &str) -> bool {
    value.len() == 66
        && value.starts_with("0x")
        && value[2..].chars().all(|ch| ch.is_ascii_hexdigit())
}

pub(super) fn hex_quantity(value: &str) -> Option<String> {
    crate::desktop::explorer_values::parse_wei(value.trim()).ok().map(|number| format!("{number:#x}"))
}

pub(super) fn quantity_to_u64(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    u64::from_str_radix(text.trim_start_matches("0x"), 16).ok()
}

fn quantity_to_dec(value: &Value) -> String {
    quantity_to_u64(value)
        .map(|number| number.to_string())
        .unwrap_or_else(|| value.as_str().unwrap_or("unknown").to_string())
}

pub(super) fn wei_to_ether(value: &Value) -> String {
    crate::desktop::explorer_values::format_wei_value(value).unwrap_or_else(|| "unknown".into())
}

fn short_hex(value: &str) -> String {
    if value.len() <= 16 {
        value.to_string()
    } else {
        format!("{}…{}", &value[..8], &value[value.len() - 6..])
    }
}

pub(super) fn rpc_error(value: &Value) -> Option<String> {
    value.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("RPC request failed")
            .to_string()
    })
}

pub(super) async fn rpc_call(
    client: &reqwest::Client,
    rpc: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let response = client
        .post(rpc)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .map_err(|error| format!("Could not reach the node: {error}"))?;
    let body = response.text().await.map_err(|error| error.to_string())?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|error| format!("Node returned invalid JSON: {error}"))?;
    if let Some(error) = rpc_error(&value) {
        return Err(error);
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

pub async fn lookup_chain(rpc: &str, query: &str) -> Result<String, String> {
    let client = reqwest::Client::new();
    match classify_chain_query(query) {
        ChainQuery::Invalid => Err("Enter an address, a 32-byte hash, or a block number.".into()),
        ChainQuery::Address(address) => {
            let (balance, code, nonce) = tokio::try_join!(
                rpc_call(&client, rpc, "eth_getBalance", json!([address, "latest"])),
                rpc_call(&client, rpc, "eth_getCode", json!([address, "latest"])),
                rpc_call(
                    &client,
                    rpc,
                    "eth_getTransactionCount",
                    json!([address, "latest"])
                ),
            )?;
            let code = code.as_str().and_then(|code| {
                let hex = code.strip_prefix("0x")?;
                (hex.len() % 2 == 0 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hex)
            });
            let kind = match code {
                Some("") => "Address",
                Some(_) => "Contract",
                None => "Address or contract (code unavailable)",
            };
            let code_size = code.map(|code| (code.len() / 2).to_string()).unwrap_or_else(|| "unknown".into());
            Ok(format!(
                "{kind}\n{address}\n\nBalance   {} ETH\nNonce     {}\nCode      {code_size} bytes",
                wei_to_ether(&balance),
                quantity_to_dec(&nonce),
            ))
        }
        ChainQuery::Hash(hash) => {
            let tx = rpc_call(&client, rpc, "eth_getTransactionByHash", json!([hash])).await?;
            if !tx.is_null() {
                let receipt = rpc_call(&client, rpc, "eth_getTransactionReceipt", json!([hash])).await;
                return Ok(format_transaction(&tx, receipt.as_ref().map_err(|_| ())));
            }
            let block = rpc_call(&client, rpc, "eth_getBlockByHash", json!([hash, false])).await?;
            if block.is_null() {
                Err("No transaction or block has that hash.".into())
            } else {
                Ok(format_block(&block))
            }
        }
        ChainQuery::BlockNumber(number) => {
            let tag = hex_quantity(&number).ok_or("Block number is outside the supported uint256 range.")?;
            let block = rpc_call(&client, rpc, "eth_getBlockByNumber", json!([tag, false])).await?;
            if block.is_null() {
                Err(format!("Block {number} does not exist."))
            } else {
                Ok(format_block(&block))
            }
        }
    }
}

fn format_block(block: &Value) -> String {
    let hash = block
        .get("hash")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    let parent = block
        .get("parentHash")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let txs = block
        .get("transactions")
        .and_then(Value::as_array)
        .map(|items| items.len().to_string())
        .unwrap_or_else(|| "unknown".into());
    format!(
        "Block #{}\nHash        {hash}\nParent      {parent}\nTimestamp   {}\nTransactions {txs}\nGas used    {}",
        quantity_to_dec(block.get("number").unwrap_or(&Value::Null)),
        quantity_to_dec(block.get("timestamp").unwrap_or(&Value::Null)),
        quantity_to_dec(block.get("gasUsed").unwrap_or(&Value::Null)),
    )
}

pub(super) fn format_transaction(tx: &Value, receipt: Result<&Value, ()>) -> String {
    use crate::desktop::explorer_values::{classify_receipt, ReceiptObservation, ReceiptStatus};
    let hash = tx.get("hash").and_then(Value::as_str).unwrap_or("unknown");
    let to = match tx.get("to") {
        Some(Value::Null) => "Contract creation",
        Some(Value::String(address)) => address.as_str(),
        _ => "unknown",
    };
    let mined = tx.get("blockNumber").and_then(Value::as_str)
        .is_some_and(|number| number.starts_with("0x") && crate::desktop::explorer_values::parse_wei(number).is_ok());
    let observation = match receipt {
        Err(()) => ReceiptObservation::ReadError,
        Ok(value) if value.is_null() && tx.get("blockNumber") == Some(&Value::Null) => ReceiptObservation::PendingTransaction,
        Ok(value) if value.is_null() && mined => ReceiptObservation::MinedReceiptMissing,
        Ok(value) if value.is_object() && mined => ReceiptObservation::Receipt { status: value.get("status").and_then(Value::as_str) },
        _ => ReceiptObservation::Unknown,
    };
    let status = match classify_receipt(observation) {
        ReceiptStatus::Pending => "pending",
        ReceiptStatus::Error => "unknown (receipt lookup failed)",
        ReceiptStatus::MinedMissing => "unknown (mined transaction has no receipt)",
        ReceiptStatus::Unknown => "unknown",
        ReceiptStatus::Success => "success",
        ReceiptStatus::Revert => "reverted",
    };
    let receipt = receipt.ok();
    let created = receipt.and_then(|receipt| receipt.get("contractAddress"))
        .and_then(Value::as_str).filter(|address| !address.is_empty())
        .map_or_else(String::new, |address| format!("\nCreated     {address}"));
    let input = tx.get("input").and_then(Value::as_str);
    let input_hex = input.and_then(|input| input.strip_prefix("0x"))
        .filter(|hex| hex.len() % 2 == 0 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let selector = match input_hex {
        Some(hex) if hex.len() >= 8 => input.and_then(|input| input.get(..10)).unwrap_or("unknown"),
        Some(_) => "none",
        None => "unknown",
    };
    let input_bytes = input_hex.map(|hex| (hex.len() / 2).to_string()).unwrap_or_else(|| "unknown".into());
    let logs = receipt.and_then(|receipt| receipt.get("logs")).and_then(Value::as_array)
        .map(|logs| logs.len().to_string()).unwrap_or_else(|| "unknown".into());
    let gas_used = receipt.and_then(|receipt| receipt.get("gasUsed")).unwrap_or(&Value::Null);
    format!(
        "Transaction\nHash      {hash}\nStatus    {status}\nBlock     {}\nFrom      {}\nTo        {to}{created}\nValue     {} ETH\nNonce     {}\nGas used  {} of {}\nLogs      {logs}\nSelector  {selector}\nInput     {input_bytes} bytes\n\n{}",
        quantity_to_dec(tx.get("blockNumber").unwrap_or(&Value::Null)),
        tx.get("from").and_then(Value::as_str).unwrap_or("unknown"),
        wei_to_ether(tx.get("value").unwrap_or(&Value::Null)),
        quantity_to_dec(tx.get("nonce").unwrap_or(&Value::Null)),
        quantity_to_dec(gas_used),
        quantity_to_dec(tx.get("gas").unwrap_or(&Value::Null)),
        input.unwrap_or("unknown"),
    )
}

/// Newest blocks and transactions, at most `limit` of each. Blocks are read
/// newest first; the scan stops once both lists are full or after `limit`
/// blocks without transactions beyond the first page (an idle local chain).
pub async fn latest_chain(
    rpc: &str,
    limit: u64,
    fork_chain_id: Option<u64>,
) -> Result<(u64, Vec<ChainRow>, Vec<ChainRow>), String> {
    let client = reqwest::Client::new();
    let head = rpc_call(&client, rpc, "eth_blockNumber", json!([])).await?;
    let head = quantity_to_u64(&head).ok_or("The node returned an invalid block number.")?;
    let limit = limit.clamp(1, 100);
    let mut blocks = Vec::new();
    let mut transactions = Vec::new();
    let mut number = head;
    loop {
        let block = rpc_call(
            &client,
            rpc,
            "eth_getBlockByNumber",
            json!([format!("0x{number:x}"), true]),
        )
        .await?;
        if !block.is_null() {
            let hash = block.get("hash").and_then(Value::as_str).unwrap_or("");
            let txs = block.get("transactions").and_then(Value::as_array).cloned().unwrap_or_default();
            if (blocks.len() as u64) < limit {
                blocks.push(ChainRow {
                    title: format!("#{number}"),
                    detail: format!("{} tx  {}", txs.len(), short_hex(hash)),
                    query: number.to_string(),
                    to: None,
                    selector: None,
                });
            }
            for tx in txs.iter().rev() {
                if transactions.len() as u64 >= limit {
                    break;
                }
                let tx_hash = tx.get("hash").and_then(Value::as_str).unwrap_or("");
                let to = tx.get("to").and_then(Value::as_str).map(short_hex).unwrap_or_else(|| "create".into());
                let selector = tx.get("input").and_then(Value::as_str).filter(|data| data.len() >= 10).map(|data| data[..10].to_string()).unwrap_or_default();
                transactions.push(ChainRow {
                    title: short_hex(tx_hash),
                    detail: format!("#{number}  {} {}  to {to}{}", wei_to_ether(tx.get("value").unwrap_or(&Value::Null)), crate::desktop::toolchain::native_token(fork_chain_id), if selector.is_empty() { String::new() } else { format!("  {selector}") }),
                    query: tx_hash.to_string(),
                    to: tx.get("to").and_then(Value::as_str).map(str::to_string),
                    selector: (!selector.is_empty()).then(|| selector.clone()),
                });
            }
        }
        let scanned = head - number + 1;
        let full = blocks.len() as u64 >= limit && transactions.len() as u64 >= limit;
        if number == 0 || full || scanned >= limit * 4 {
            break;
        }
        number -= 1;
    }
    Ok((head, blocks, transactions))
}
