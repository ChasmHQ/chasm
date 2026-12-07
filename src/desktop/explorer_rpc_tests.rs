use super::session::lookup_chain;
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::{Arc, Mutex}};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Clone)]
struct RpcState {
    responses: Arc<HashMap<&'static str, Value>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn rpc_handler(State(state): State<RpcState>, Json(request): Json<Value>) -> Json<Value> {
    state.requests.lock().unwrap().push(request.clone());
    let method = request["method"].as_str().unwrap_or("");
    let response = state.responses.get(method).cloned().unwrap_or_else(|| {
        json!({"error": {"code": -32601, "message": "unexpected method"}})
    });
    let mut response = response;
    response["jsonrpc"] = json!("2.0");
    response["id"] = request["id"].clone();
    Json(response)
}

struct RpcServer {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    task: JoinHandle<()>,
}

impl RpcServer {
    async fn start(responses: HashMap<&'static str, Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = RpcState {
            responses: Arc::new(responses),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let requests = state.requests.clone();
        let app = Router::new().route("/", post(rpc_handler)).with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, requests, task }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for RpcServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn transaction(block: Value, value: Value) -> Value {
    json!({
        "hash": format!("0x{}", "a".repeat(64)),
        "blockNumber": block,
        "from": "0x1111111111111111111111111111111111111111",
        "to": "0x2222222222222222222222222222222222222222",
        "value": value,
        "nonce": "0x0",
        "gas": "0x5208",
        "input": "0x"
    })
}

async fn lookup_transaction(tx: Value, receipt_response: Value) -> (String, Vec<Value>) {
    let hash = tx["hash"].as_str().unwrap().to_string();
    let server = RpcServer::start(HashMap::from([
        ("eth_getTransactionByHash", json!({"result": tx})),
        ("eth_getTransactionReceipt", receipt_response),
    ])).await;
    let output = lookup_chain(&server.url, &hash).await.unwrap();
    (output, server.requests())
}

#[tokio::test]
async fn null_receipt_distinguishes_unmined_and_mined_transactions() {
    for (block, expected) in [
        (Value::Null, "Status    pending"),
        (json!("0x2"), "Status    unknown (mined transaction has no receipt)"),
    ] {
        let (output, requests) = lookup_transaction(transaction(block, json!("0x0")), json!({"result": null})).await;
        assert!(output.contains(expected), "{output}");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], "eth_getTransactionByHash");
        assert_eq!(requests[1]["method"], "eth_getTransactionReceipt");
    }
}

#[tokio::test]
async fn receipt_error_is_unknown_even_for_unmined_transaction() {
    let (output, _) = lookup_transaction(
        transaction(Value::Null, json!("0x0")),
        json!({"error": {"code": -32000, "message": "receipt unavailable"}}),
    ).await;
    assert!(output.contains("Status    unknown (receipt lookup failed)"), "{output}");
    assert!(!output.contains("Status    pending"), "{output}");
}

#[tokio::test]
async fn malformed_receipt_status_is_unknown() {
    for status in [json!("0x2"), json!("0x01"), json!("garbage"), Value::Null, json!(1)] {
        let (output, _) = lookup_transaction(
            transaction(json!("0x2"), json!("0x0")),
            json!({"result": {"status": status}}),
        ).await;
        assert!(output.contains("Status    unknown\n"), "{output}");
        assert!(!output.contains("Status    success"), "{output}");
        assert!(!output.contains("Status    reverted"), "{output}");
    }
}

#[tokio::test]
async fn transaction_value_above_u128_is_exact_and_malformed_is_unknown() {
    for (value, expected) in [
        (json!("0x100000000000000000000000000000000"), "Value     340282366920938463463.374607431768211456 ETH"),
        (json!("0xnothex"), "Value     unknown ETH"),
        (Value::Null, "Value     unknown ETH"),
    ] {
        let (output, _) = lookup_transaction(transaction(Value::Null, value), json!({"result": null})).await;
        assert!(output.contains(expected), "{output}");
    }
}

#[tokio::test]
async fn balance_above_u128_is_exact_and_malformed_is_unknown() {
    for (balance, expected) in [
        (json!("0x100000000000000000000000000000000"), "Balance   340282366920938463463.374607431768211456 ETH"),
        (json!("0xnothex"), "Balance   unknown ETH"),
    ] {
        let server = RpcServer::start(HashMap::from([
            ("eth_getBalance", json!({"result": balance})),
            ("eth_getCode", json!({"result": "0x"})),
            ("eth_getTransactionCount", json!({"result": "0x0"})),
        ])).await;
        let output = lookup_chain(&server.url, "0x1111111111111111111111111111111111111111").await.unwrap();
        assert!(output.contains(expected), "{output}");
        assert_eq!(server.requests().len(), 3);
    }
}

#[tokio::test]
async fn overflowing_block_number_never_requests_block_zero() {
    let server = RpcServer::start(HashMap::from([
        ("eth_getBlockByNumber", json!({"result": {"number": "0x0"}})),
    ])).await;
    let overflow = "115792089237316195423570985008687907853269984665640564039457584007913129639936";
    let error = lookup_chain(&server.url, overflow).await.unwrap_err();
    assert!(error.contains("outside the supported uint256 range"), "{error}");
    assert!(server.requests().is_empty());
}
